//! On-disk layout of one recording:
//!
//! ```text
//! recordings/<channel>/<YYYY-MM-DD_HH-MM-SS>/
//!   manifest.json        snapshot (atomic replace)
//!   journal.ndjson       append-only source of truth
//!   metadata.json        portable summary, written at finalize
//!   recording.ts|mp4     assembled output
//!   segments/            E00-0000001000.ts ... (kept until verified)
//! ```

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use url::Url;

use crate::{Error, Result, hls::MediaType};

pub const MANIFEST_FILE: &str = "manifest.json";
pub const JOURNAL_FILE: &str = "journal.ndjson";
pub const METADATA_FILE: &str = "metadata.json";
pub const SEGMENTS_DIR: &str = "segments";

#[derive(Debug, Clone)]
pub struct RecordingLayout {
    root: PathBuf,
}

impl RecordingLayout {
    /// Creates `<output>/<channel>/<timestamp>` (suffixing `-2`, `-3`, ... on
    /// collision). `channel` must already be a validated slug.
    pub fn create_new(output_dir: &Path, channel: &str, started: DateTime<Local>) -> Result<Self> {
        if channel.is_empty() || channel.contains(['/', '\\', '.']) {
            return Err(Error::InvalidChannel(channel.to_owned()));
        }
        let parent = output_dir.join(channel);
        std::fs::create_dir_all(&parent).map_err(|e| Error::io(format!("creating {}", parent.display()), e))?;
        let stamp = started.format("%Y-%m-%d_%H-%M-%S").to_string();
        for n in 1..1000 {
            let name = if n == 1 { stamp.clone() } else { format!("{stamp}-{n}") };
            let root = parent.join(name);
            match std::fs::create_dir(&root) {
                Ok(()) => {
                    let layout = Self { root };
                    layout.ensure_dirs()?;
                    return Ok(layout);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::io(format!("creating {}", root.display()), e)),
            }
        }
        Err(Error::Manifest("could not allocate a recording directory".into()))
    }

    /// Opens an existing recording directory.
    pub fn open(root: &Path) -> Result<Self> {
        let layout = Self { root: root.to_path_buf() };
        if !layout.journal_path().is_file() && !layout.manifest_path().is_file() {
            return Err(Error::Recovery(format!("{} is not a KickCapture recording directory", root.display())));
        }
        layout.ensure_dirs()?;
        Ok(layout)
    }

    fn ensure_dirs(&self) -> Result<()> {
        let seg = self.segments_dir();
        std::fs::create_dir_all(&seg).map_err(|e| Error::io(format!("creating {}", seg.display()), e))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn recording_id(&self) -> String {
        self.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn segments_dir(&self) -> PathBuf {
        self.root.join(SEGMENTS_DIR)
    }

    pub fn manifest_path(&self) -> PathBuf {
        self.root.join(MANIFEST_FILE)
    }

    pub fn journal_path(&self) -> PathBuf {
        self.root.join(JOURNAL_FILE)
    }

    pub fn metadata_path(&self) -> PathBuf {
        self.root.join(METADATA_FILE)
    }

    /// `recording.ts`, or `recording_part02.mp4` for later fMP4 parts.
    pub fn output_name(media: MediaType, part: usize) -> String {
        let ext = media.output_extension();
        if part <= 1 { format!("recording.{ext}") } else { format!("recording_part{part:02}.{ext}") }
    }

    pub fn segment_name(epoch: u32, sequence: u64, ext: &str) -> String {
        format!("E{epoch:02}-{sequence:012}.{ext}")
    }

    pub fn init_name(id: &str) -> String {
        format!("init-{id}.mp4")
    }

    /// Prefetched (not yet committed) payloads, keyed by URI path.
    pub fn prefetch_name(uri: &Url, ext: &str) -> String {
        let h = blake3::hash(uri.path().as_bytes()).to_hex();
        format!("prefetch-{}.{ext}", &h[..16])
    }

    pub fn segment_path(&self, name: &str) -> PathBuf {
        self.segments_dir().join(name)
    }

    /// Parses `E01-000000001234.ts` back to `(epoch, sequence)`.
    pub fn parse_segment_name(name: &str) -> Option<(u32, u64)> {
        let stem = name.strip_prefix('E')?;
        let (epoch, rest) = stem.split_once('-')?;
        let (seq, _ext) = rest.split_once('.')?;
        Some((epoch.parse().ok()?, seq.parse().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_roundtrip() {
        let n = RecordingLayout::segment_name(1, 1234, "ts");
        assert_eq!(n, "E01-000000001234.ts");
        assert_eq!(RecordingLayout::parse_segment_name(&n), Some((1, 1234)));
        assert_eq!(RecordingLayout::parse_segment_name("init-abc.mp4"), None);
        assert_eq!(RecordingLayout::output_name(MediaType::Mpegts, 1), "recording.ts");
        assert_eq!(RecordingLayout::output_name(MediaType::Fmp4, 2), "recording_part02.mp4");
    }

    #[test]
    fn creates_unique_dirs_and_rejects_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let now = Local::now();
        let a = RecordingLayout::create_new(tmp.path(), "xqc", now).unwrap();
        let b = RecordingLayout::create_new(tmp.path(), "xqc", now).unwrap();
        assert_ne!(a.root(), b.root());
        assert!(a.segments_dir().is_dir());
        assert!(RecordingLayout::create_new(tmp.path(), "..", now).is_err());
    }
}
