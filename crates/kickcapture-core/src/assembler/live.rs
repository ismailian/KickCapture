//! Output assembled *while* recording (MPEG-TS only).
//!
//! Segments are appended strictly in key order once every earlier segment
//! is settled (recorded or declared missing). After each append the new
//! file length is journaled (`Appended { end }`), so after a crash the
//! output is truncated back to the last journaled length and appending
//! continues; nothing is ever re-assembled from scratch. Stopping a
//! recording is therefore instant, and with `preserve_segments = false`
//! each segment file can be deleted as soon as its append is journaled.

use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use crate::{Error, Result};

#[derive(Debug)]
pub struct LiveWriter {
    path: PathBuf,
    file: File,
    end: u64,
    fsync: bool,
    buf: Vec<u8>,
}

impl LiveWriter {
    /// Opens (or creates) the live output. `journaled_end` is the length the
    /// journal vouches for: a longer file is a torn append and is truncated;
    /// a shorter one means data the journal relies on is gone (error).
    pub fn open(path: &Path, journaled_end: u64, fsync: bool) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
        let len = file.metadata().map_err(|e| Error::io("reading live output size", e))?.len();
        if len < journaled_end {
            return Err(Error::Assembly(format!(
                "{} is {len} bytes but the journal records {journaled_end}; it was truncated or replaced",
                path.display()
            )));
        }
        if len > journaled_end {
            tracing::info!(torn = len - journaled_end, "truncating an unjournaled tail from the live output");
            file.set_len(journaled_end).map_err(|e| Error::io("truncating live output", e))?;
        }
        Ok(Self { path: path.to_path_buf(), file, end: journaled_end, fsync, buf: Vec::new() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn end(&self) -> u64 {
        self.end
    }

    /// Drops anything past the last complete append (e.g. after a failed
    /// write) and flushes the file to disk.
    pub fn close(self) -> Result<u64> {
        self.file.set_len(self.end).map_err(|e| Error::io("truncating live output", e))?;
        self.file.sync_all().map_err(|e| Error::io("syncing live output", e))?;
        Ok(self.end)
    }

    /// Appends one segment file and returns the new length. Blocking.
    pub fn append(&mut self, segment: &Path) -> Result<u64> {
        self.buf.clear();
        File::open(segment)
            .and_then(|mut f| f.read_to_end(&mut self.buf))
            .map_err(|e| Error::io(format!("reading {}", segment.display()), e))?;
        if self.buf.first() != Some(&0x47) {
            return Err(Error::InvalidMedia(format!("{} is not MPEG-TS", segment.display())));
        }
        let ctx = |what: &str| format!("{what} {}", self.path.display());
        self.file.seek(SeekFrom::Start(self.end)).map_err(|e| Error::io(ctx("seeking"), e))?;
        self.file.write_all(&self.buf).map_err(|e| Error::io(ctx("appending to"), e))?;
        if self.fsync {
            self.file.sync_data().map_err(|e| Error::io(ctx("syncing"), e))?;
        }
        self.end += self.buf.len() as u64;
        // Keep the reusable buffer from pinning an unusually large segment.
        if self.buf.capacity() > 32 * 1024 * 1024 {
            self.buf = Vec::new();
        }
        Ok(self.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(n: usize, fill: u8) -> Vec<u8> {
        let mut v = vec![fill; 188 * n];
        for p in v.chunks_mut(188) {
            p[0] = 0x47;
        }
        v
    }

    #[test]
    fn appends_and_recovers_from_torn_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("recording.ts");
        let (a, b) = (tmp.path().join("a.ts"), tmp.path().join("b.ts"));
        std::fs::write(&a, ts(2, 1)).unwrap();
        std::fs::write(&b, ts(3, 2)).unwrap();

        let mut w = LiveWriter::open(&out, 0, false).unwrap();
        let end_a = w.append(&a).unwrap();
        assert_eq!(end_a, 376);
        w.append(&b).unwrap();
        drop(w);

        // Crash after `b` was written but before it was journaled.
        let mut w = LiveWriter::open(&out, end_a, false).unwrap();
        assert_eq!(std::fs::metadata(&out).unwrap().len(), end_a);
        assert_eq!(w.append(&b).unwrap(), 376 + 564);
        drop(w);
        let mut expected = ts(2, 1);
        expected.extend(ts(3, 2));
        assert_eq!(std::fs::read(&out).unwrap(), expected);

        // An output shorter than the journal says is refused.
        assert!(LiveWriter::open(&out, 10_000, false).is_err());
    }

    #[test]
    fn rejects_non_ts_segments() {
        let tmp = tempfile::tempdir().unwrap();
        let bad = tmp.path().join("x.ts");
        std::fs::write(&bad, b"<html>").unwrap();
        let mut w = LiveWriter::open(&tmp.path().join("o.ts"), 0, false).unwrap();
        assert!(w.append(&bad).is_err());
        assert_eq!(w.end(), 0);
    }
}
