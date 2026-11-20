//! One timeline for everything: "stream time", seconds from the start of
//! `recording.ts`.
//!
//! `recording.ts` is the recorded segments appended in key order, so each
//! segment is a known byte range of the file and a known span of stream
//! time. Missing segments are simply absent: stream time skips over them,
//! and chat sent during a gap maps to nothing. Wall-clock times come from
//! each segment's `EXT-X-PROGRAM-DATE-TIME`.

use std::{
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use kickcapture_core::{
    hls::MediaType,
    recorder::RecordingStatus,
    storage::{MANIFEST_FILE, Manifest, RecordingLayout},
};

use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub key: (u32, u64),
    /// Stream time where this segment starts.
    pub start: f64,
    pub duration: f64,
    /// Byte range in `recording.ts`.
    pub offset: u64,
    pub size: u64,
    /// Wall-clock time of the segment's first frame.
    pub wall: Option<DateTime<Utc>>,
}

impl Span {
    pub fn end(&self) -> f64 {
        self.start + self.duration
    }
}

#[derive(Debug, Clone)]
pub struct Timeline {
    pub spans: Vec<Span>,
    pub duration: f64,
    pub output: PathBuf,
    pub manifest: Manifest,
}

impl Timeline {
    /// Builds and checks the timeline of the recording in `dir`.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(MANIFEST_FILE);
        if !path.is_file() {
            return Err(Error::Recording(format!("{} is not a KickCapture recording (no {MANIFEST_FILE})", dir.display())));
        }
        let mut manifest = Manifest::load(&path)?;
        if !manifest.status.is_terminal() {
            return Err(Error::Recording(format!(
                "the recording is not finished (status {}); wait for it or run `kickcapture recover`",
                manifest.status
            )));
        }
        if manifest.media_type != Some(MediaType::Mpegts) {
            return Err(Error::Unsupported("clips need an MPEG-TS recording (Kick streams are MPEG-TS)".into()));
        }
        let name = RecordingLayout::output_name(MediaType::Mpegts, 1);
        let output = dir.join(&name);
        if !manifest.outputs.iter().any(|o| o.filename == name) {
            return Err(Error::Recording(format!("no {name}; run `kickcapture recover <dir>` to assemble it")));
        }
        let file_len = std::fs::metadata(&output).map_err(|e| Error::io(format!("reading {}", output.display()), e))?.len();

        manifest.sort();
        let started = manifest.started_at;
        let mut spans = Vec::with_capacity(manifest.segments.len());
        let (mut offset, mut t) = (0u64, 0f64);
        for s in &manifest.segments {
            let duration = if s.duration.is_finite() && s.duration > 0.0 { s.duration } else { 0.0 };
            let wall = s
                .program_date_time
                .as_deref()
                .and_then(|p| DateTime::parse_from_rfc3339(p).ok())
                .map(|d| d.with_timezone(&Utc))
                .or_else(|| started.map(|st| st + chrono::Duration::milliseconds((t * 1000.0) as i64)));
            spans.push(Span { key: (s.epoch, s.sequence), start: t, duration, offset, size: s.size, wall });
            offset += s.size;
            t += duration;
        }
        if offset != file_len {
            return Err(Error::Recording(format!(
                "{name} ({file_len} bytes) does not match the manifest ({offset} bytes); run `kickcapture recover --no-resume <dir>`"
            )));
        }
        check_boundaries(&output, &spans)?;
        if manifest.status == RecordingStatus::Failed {
            tracing::warn!("the recording ended with an error; clipping what was captured");
        }
        Ok(Self { spans, duration: t, output, manifest })
    }

    /// Stream time of a wall-clock instant, if it falls inside a recorded segment.
    pub fn stream_time(&self, wall: DateTime<Utc>) -> Option<f64> {
        let i = self.spans.partition_point(|s| s.wall.is_some_and(|w| w <= wall));
        let s = self.spans.get(i.checked_sub(1)?)?;
        let into = (wall - s.wall?).num_milliseconds() as f64 / 1000.0;
        (into < s.duration + 0.5).then_some(s.start + into.min(s.duration))
    }

    /// Wall-clock instant of a stream time.
    pub fn wall_time(&self, t: f64) -> Option<DateTime<Utc>> {
        let s = self.span_at(t)?;
        Some(s.wall? + chrono::Duration::milliseconds(((t - s.start) * 1000.0) as i64))
    }

    /// Index of the segment containing stream time `t` (the last one for `t >= duration`).
    pub fn index_at(&self, t: f64) -> Option<usize> {
        if self.spans.is_empty() {
            return None;
        }
        Some(self.spans.partition_point(|s| s.start <= t).saturating_sub(1))
    }

    fn span_at(&self, t: f64) -> Option<&Span> {
        self.spans.get(self.index_at(t)?)
    }

    /// The whole segments covering `[start, end)`: their index range.
    pub fn covering(&self, start: f64, end: f64) -> Option<std::ops::Range<usize>> {
        let a = self.index_at(start)?;
        let b = self.index_at((end - 1e-6).max(start))?;
        Some(a..b + 1)
    }
}

/// Every segment boundary must be a TS packet boundary.
fn check_boundaries(path: &Path, spans: &[Span]) -> Result<()> {
    let mut f = std::fs::File::open(path).map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
    let mut b = [0u8; 1];
    for s in spans.iter().filter(|s| s.size > 0) {
        f.seek(SeekFrom::Start(s.offset)).and_then(|_| f.read_exact(&mut b)).map_err(|e| Error::io("reading the recording", e))?;
        if b[0] != 0x47 {
            return Err(Error::Recording(format!(
                "segment {}/{} does not start a TS packet in the recording; run `kickcapture recover --no-resume <dir>`",
                s.key.0, s.key.1
            )));
        }
    }
    Ok(())
}
