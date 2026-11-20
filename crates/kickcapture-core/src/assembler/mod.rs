//! Reconstructs the final recording from verified segments, without
//! decoding or re-encoding.
//!
//! * MPEG-TS: segments are self-contained; concatenating them in media
//!   sequence order yields a valid transport stream.
//! * Fragmented MP4: the initialization section is written once, followed by
//!   its media fragments. When the init section changes (discontinuity /
//!   new rendition), a new output part is started instead of producing an
//!   invalid file.
//!
//! Blocking by design (large sequential I/O); run via `spawn_blocking`.

mod fragmented_mp4;
mod live;
mod mpegts;

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub use fragmented_mp4::walk_boxes;
pub use live::LiveWriter;
pub(crate) use mpegts::validate_output as validate_ts_output;
pub use mpegts::{TS_PACKET, check_ts};

use crate::{
    Error, Result,
    hls::MediaType,
    storage::{Manifest, OutputRecord, RecordingLayout, SegmentRecord},
};

#[derive(Debug, Default)]
pub struct AssemblyReport {
    pub outputs: Vec<OutputRecord>,
    /// Segments that were journaled but are absent or corrupt on disk.
    pub unusable: Vec<(u32, u64, String)>,
    pub warnings: Vec<String>,
    pub elapsed: Duration,
}

impl AssemblyReport {
    pub fn verified(&self) -> bool {
        !self.outputs.is_empty() && self.outputs.iter().all(|o| o.verified) && self.unusable.is_empty()
    }
}

const OUT_BUFFER: usize = 4 * 1024 * 1024;

struct OutputWriter {
    final_path: PathBuf,
    part_path: PathBuf,
    writer: std::io::BufWriter<std::fs::File>,
    size: u64,
    segments: u64,
}

impl OutputWriter {
    fn create(path: PathBuf) -> Result<Self> {
        let part_path = crate::downloader::part_path(&path);
        let file = std::fs::File::create(&part_path)
            .map_err(|e| Error::io(format!("creating {}", part_path.display()), e))?;
        Ok(Self {
            final_path: path,
            part_path,
            writer: std::io::BufWriter::with_capacity(OUT_BUFFER, file),
            size: 0,
            segments: 0,
        })
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer
            .write_all(bytes)
            .map_err(|e| Error::io(format!("writing {}", self.part_path.display()), e))?;
        self.size += bytes.len() as u64;
        Ok(())
    }

    fn finish(self, validate: impl Fn(&Path) -> Result<()>) -> Result<OutputRecord> {
        let Self { final_path, part_path, writer, size, segments } = self;
        let file = writer
            .into_inner()
            .map_err(|e| Error::io(format!("flushing {}", part_path.display()), e.into_error()))?;
        file.sync_all().map_err(|e| Error::io(format!("syncing {}", part_path.display()), e))?;
        drop(file);
        std::fs::rename(&part_path, &final_path)
            .map_err(|e| Error::io(format!("renaming {}", final_path.display()), e))?;
        let on_disk = std::fs::metadata(&final_path)
            .map_err(|e| Error::io(format!("reading {}", final_path.display()), e))?
            .len();
        let verified = on_disk == size && size > 0 && validate(&final_path).is_ok();
        Ok(OutputRecord {
            filename: final_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            size,
            segments,
            verified,
        })
    }
}

/// Reads a segment into `buf` (reused across segments) and optionally
/// verifies its checksum.
fn load_segment(path: &Path, expected: Option<&str>, buf: &mut Vec<u8>) -> std::result::Result<(), String> {
    buf.clear();
    let mut f = std::fs::File::open(path).map_err(|e| format!("cannot open: {e}"))?;
    f.read_to_end(buf).map_err(|e| format!("cannot read: {e}"))?;
    if let Some(exp) = expected {
        let actual = blake3::hash(buf).to_hex();
        if actual.as_str() != exp {
            return Err("checksum mismatch".into());
        }
    }
    Ok(())
}

/// Assembles all segments listed in `manifest` into output file(s) in the
/// recording directory. Existing outputs are replaced atomically.
pub fn assemble(layout: &RecordingLayout, manifest: &Manifest, verify_checksums: bool) -> Result<AssemblyReport> {
    let started = Instant::now();
    let media = manifest.media_type.unwrap_or(MediaType::Mpegts);
    let mut segments: Vec<&SegmentRecord> = manifest.segments.iter().collect();
    segments.sort_unstable_by_key(|s| (s.epoch, s.sequence));
    if segments.is_empty() {
        return Err(Error::Assembly("no recorded segments".into()));
    }
    let mut report = match media {
        MediaType::Mpegts => mpegts::assemble(layout, &segments, verify_checksums)?,
        MediaType::Fmp4 => fragmented_mp4::assemble(layout, manifest, &segments, verify_checksums)?,
    };
    // Stale parts from an earlier assembly with more parts.
    for n in report.outputs.len() + 1..=report.outputs.len() + 8 {
        let stale = layout.root().join(RecordingLayout::output_name(media, n));
        if n > 1 && stale.exists() {
            let _ = std::fs::remove_file(stale);
        }
    }
    if !manifest.missing_segments.is_empty() {
        report.warnings.push(format!(
            "{} segment(s) are missing from the source capture; the recording has gaps",
            manifest.missing_segments.len()
        ));
    }
    report.elapsed = started.elapsed();
    Ok(report)
}
