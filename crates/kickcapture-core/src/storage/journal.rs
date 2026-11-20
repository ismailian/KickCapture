use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::manifest::{InitRecord, MissingRecord, OutputRecord, SegmentRecord, SessionInfo};
use crate::{Error, Result, recorder::RecordingStatus};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JournalEntry {
    Session(SessionInfo),
    Segment(SegmentRecord),
    Init(InitRecord),
    Missing(MissingRecord),
    /// A previously journaled segment turned out unusable (absent / corrupt
    /// on disk): it becomes a gap.
    Discard(MissingRecord),
    Epoch { epoch: u32, reason: String },
    /// A segment was appended to the live output; `end` is the output's
    /// length after the append (crash recovery truncates back to it).
    Appended { epoch: u32, sequence: u64, end: u64 },
    Status { status: RecordingStatus, at: DateTime<Utc>, reason: Option<String> },
    Outputs { outputs: Vec<OutputRecord> },
}

/// Append-only NDJSON journal. Writes run on the blocking pool so the async
/// coordinator never stalls on `fsync`.
#[derive(Debug, Clone)]
pub struct Journal {
    file: Arc<Mutex<std::fs::File>>,
    path: PathBuf,
}

impl Journal {
    pub fn open(path: &Path) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
        // If a previous run crashed mid-line, terminate that torn line so new
        // entries are never glued onto it.
        let ends_cleanly = (|| -> std::io::Result<bool> {
            use std::io::{Read, Seek, SeekFrom};
            let mut f = std::fs::File::open(path)?;
            let len = f.seek(SeekFrom::End(0))?;
            if len == 0 {
                return Ok(true);
            }
            f.seek(SeekFrom::End(-1))?;
            let mut b = [0u8; 1];
            f.read_exact(&mut b)?;
            Ok(b[0] == b'\n')
        })()
        .map_err(|e| Error::io(format!("inspecting {}", path.display()), e))?;
        let mut file = file;
        if !ends_cleanly {
            file.write_all(b"\n").map_err(|e| Error::io(format!("repairing {}", path.display()), e))?;
        }
        Ok(Self { file: Arc::new(Mutex::new(file)), path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one entry; with `sync` the data is fsynced before returning.
    pub async fn append(&self, entry: &JournalEntry, sync: bool) -> Result<()> {
        let mut line = serde_json::to_vec(entry).map_err(|e| Error::Manifest(e.to_string()))?;
        line.push(b'\n');
        let file = Arc::clone(&self.file);
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let mut f = file.lock().unwrap_or_else(|p| p.into_inner());
            f.write_all(&line)?;
            if sync {
                f.sync_data()?;
            }
            Ok::<_, std::io::Error>(())
        })
        .await
        .map_err(|e| Error::Manifest(format!("journal task: {e}")))?
        .map_err(|e| Error::io(format!("appending to {}", path.display()), e))
    }

    /// Blocking variant of [`Self::append`] for synchronous contexts
    /// (recovery, tooling).
    pub fn append_blocking(&self, entry: &JournalEntry, sync: bool) -> Result<()> {
        let mut line = serde_json::to_vec(entry).map_err(|e| Error::Manifest(e.to_string()))?;
        line.push(b'\n');
        let mut f = self.file.lock().unwrap_or_else(|p| p.into_inner());
        f.write_all(&line)
            .and_then(|()| if sync { f.sync_data() } else { Ok(()) })
            .map_err(|e| Error::io(format!("appending to {}", self.path.display()), e))
    }

    /// Reads all entries. A malformed *final* line (torn write during a
    /// crash) is skipped; malformed lines elsewhere are reported.
    pub fn read_all(path: &Path) -> Result<(Vec<JournalEntry>, usize)> {
        let file = std::fs::File::open(path).map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
        let reader = std::io::BufReader::with_capacity(256 * 1024, file);
        let mut entries = Vec::new();
        let mut bad: Vec<usize> = Vec::new();
        let mut total = 0usize;
        for (i, line) in reader.split(b'\n').enumerate() {
            let line = line.map_err(|e| Error::io(format!("reading {}", path.display()), e))?;
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            total = i + 1;
            match serde_json::from_slice::<JournalEntry>(&line) {
                Ok(e) => entries.push(e),
                Err(_) => bad.push(i + 1),
            }
        }
        // Only a torn last line is expected; anything else is corruption we
        // still tolerate, but count so it can be reported.
        let skipped = bad.len();
        if skipped > 0 && bad != [total] {
            tracing::warn!(lines = ?bad, "journal contains malformed lines; they were skipped");
        }
        Ok((entries, skipped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn append_and_tolerate_torn_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("journal.ndjson");
        let j = Journal::open(&path).unwrap();
        for epoch in 0..3 {
            j.append(&JournalEntry::Epoch { epoch, reason: "t".into() }, true).await.unwrap();
        }
        drop(j);
        // Simulate a crash mid-write.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(br#"{"type":"epoch","ep"#).unwrap();
        drop(f);
        let (entries, skipped) = Journal::read_all(&path).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(skipped, 1);
    }
}
