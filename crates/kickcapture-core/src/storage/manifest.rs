use std::{collections::HashSet, path::Path};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::journal::JournalEntry;
use crate::{
    Error, Result, hls::MediaType, recorder::RecordingStatus, stream::QualityInfo, util::write_atomic,
};

pub const MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceInfo {
    /// `kick` or `hls`.
    pub kind: String,
    /// Channel slug for Kick. Raw playlist URLs are credentials and are
    /// never stored.
    pub input: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub recording_id: String,
    pub channel: String,
    pub title: Option<String>,
    pub category: Option<String>,
    pub stream_id: Option<String>,
    pub started_at: DateTime<Utc>,
    pub quality: QualityInfo,
    pub media_type: MediaType,
    pub source: SourceInfo,
    pub epoch: u32,
    pub resumed: bool,
    pub tool_version: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentRecord {
    pub epoch: u32,
    pub sequence: u64,
    pub filename: String,
    pub duration: f64,
    pub size: u64,
    pub checksum: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discontinuity: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_date_time: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitRecord {
    pub id: String,
    pub filename: String,
    pub size: u64,
    pub checksum: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingRecord {
    pub epoch: u32,
    pub sequence: u64,
    pub reason: String,
    pub detected_at: DateTime<Utc>,
}

/// Progress of the output file assembled while recording (MPEG-TS).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveOutputState {
    pub filename: String,
    /// Bytes of `filename` that are journaled as complete.
    pub end: u64,
    pub segments: u64,
    /// Last appended key. Appends happen in key order, so every recorded
    /// segment at or below it is in the file.
    pub last: Option<(u32, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputRecord {
    pub filename: String,
    pub size: u64,
    pub segments: u64,
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub tool_version: String,
    pub channel: String,
    pub recording_id: String,
    pub title: Option<String>,
    pub category: Option<String>,
    pub stream_id: Option<String>,
    pub source: Option<SourceInfo>,
    pub started_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub status: RecordingStatus,
    pub end_reason: Option<String>,
    pub quality: Option<QualityInfo>,
    pub media_type: Option<MediaType>,
    pub current_epoch: u32,
    pub sessions: u32,
    pub last_media_sequence: Option<u64>,
    pub segments: Vec<SegmentRecord>,
    pub inits: Vec<InitRecord>,
    pub missing_segments: Vec<MissingRecord>,
    pub total_bytes: u64,
    pub total_duration_seconds: f64,
    pub outputs: Vec<OutputRecord>,
    #[serde(default)]
    pub live_output: Option<LiveOutputState>,
    #[serde(skip)]
    index: HashSet<(u32, u64)>,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            version: MANIFEST_VERSION,
            tool_version: crate::VERSION.to_owned(),
            channel: String::new(),
            recording_id: String::new(),
            title: None,
            category: None,
            stream_id: None,
            source: None,
            started_at: None,
            updated_at: None,
            ended_at: None,
            status: RecordingStatus::Initializing,
            end_reason: None,
            quality: None,
            media_type: None,
            current_epoch: 0,
            sessions: 0,
            last_media_sequence: None,
            segments: Vec::new(),
            inits: Vec::new(),
            missing_segments: Vec::new(),
            total_bytes: 0,
            total_duration_seconds: 0.0,
            outputs: Vec::new(),
            live_output: None,
            index: HashSet::new(),
        }
    }
}

impl Manifest {
    /// Folds one journal entry into the manifest. Idempotent for segments.
    pub fn apply(&mut self, entry: JournalEntry) {
        match entry {
            JournalEntry::Session(s) => {
                self.sessions += 1;
                if self.started_at.is_none() {
                    self.started_at = Some(s.started_at);
                }
                self.channel = s.channel;
                self.recording_id = s.recording_id;
                self.title = s.title.or(self.title.take());
                self.category = s.category.or(self.category.take());
                self.stream_id = s.stream_id;
                self.quality = Some(s.quality);
                self.media_type = Some(s.media_type);
                self.source = Some(s.source);
                self.current_epoch = self.current_epoch.max(s.epoch);
                self.tool_version = s.tool_version;
                self.ended_at = None;
            }
            JournalEntry::Segment(seg) => {
                let key = (seg.epoch, seg.sequence);
                if !self.index.insert(key) {
                    return;
                }
                self.missing_segments.retain(|m| (m.epoch, m.sequence) != key);
                self.total_bytes += seg.size;
                self.total_duration_seconds += seg.duration;
                if seg.epoch == self.current_epoch {
                    self.last_media_sequence =
                        Some(self.last_media_sequence.map_or(seg.sequence, |l| l.max(seg.sequence)));
                }
                self.segments.push(seg);
            }
            JournalEntry::Init(init) => {
                if !self.inits.iter().any(|i| i.id == init.id) {
                    self.inits.push(init);
                }
            }
            JournalEntry::Missing(m) => {
                let key = (m.epoch, m.sequence);
                if !self.index.contains(&key)
                    && !self.missing_segments.iter().any(|x| (x.epoch, x.sequence) == key)
                {
                    self.missing_segments.push(m);
                }
            }
            JournalEntry::Discard(m) => {
                let key = (m.epoch, m.sequence);
                if self.index.remove(&key)
                    && let Some(pos) = self.segments.iter().position(|s| (s.epoch, s.sequence) == key) {
                        let s = self.segments.swap_remove(pos);
                        self.total_bytes -= s.size;
                        self.total_duration_seconds -= s.duration;
                    }
                if !self.missing_segments.iter().any(|x| (x.epoch, x.sequence) == key) {
                    self.missing_segments.push(m);
                }
            }
            JournalEntry::Epoch { epoch, .. } => {
                self.current_epoch = self.current_epoch.max(epoch);
                self.last_media_sequence = None;
            }
            JournalEntry::Status { status, at, reason } => {
                self.status = status;
                self.updated_at = Some(at);
                if reason.is_some() {
                    self.end_reason = reason;
                }
                if status.is_terminal() {
                    self.ended_at = Some(at);
                }
            }
            JournalEntry::Outputs { outputs } => self.outputs = outputs,
            JournalEntry::Appended { epoch, sequence, end } => {
                let live = self.live_output.get_or_insert_with(|| LiveOutputState {
                    filename: crate::storage::RecordingLayout::output_name(MediaType::Mpegts, 1),
                    ..Default::default()
                });
                live.end = end;
                live.segments += 1;
                live.last = Some((epoch, sequence));
            }
        }
    }

    pub fn from_entries(entries: impl IntoIterator<Item = JournalEntry>) -> Self {
        let mut m = Self::default();
        for e in entries {
            m.apply(e);
        }
        m.sort();
        m
    }

    pub fn sort(&mut self) {
        self.segments.sort_unstable_by_key(|s| (s.epoch, s.sequence));
        self.missing_segments.sort_unstable_by_key(|s| (s.epoch, s.sequence));
    }

    pub fn contains(&self, epoch: u32, sequence: u64) -> bool {
        self.index.contains(&(epoch, sequence))
    }

    /// Whether a recorded segment is already inside the live output file
    /// (its own segment file may then have been deleted by design).
    pub fn is_appended(&self, epoch: u32, sequence: u64) -> bool {
        self.live_output.as_ref().and_then(|l| l.last).is_some_and(|last| (epoch, sequence) <= last)
    }

    /// Recorded segments not yet in the live output, in order.
    pub fn unappended(&self) -> impl Iterator<Item = &SegmentRecord> {
        self.segments.iter().filter(|s| !self.is_appended(s.epoch, s.sequence))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| Error::Manifest(e.to_string()))?;
        write_atomic(path, &json)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(|e| Error::io(format!("reading {}", path.display()), e))?;
        let mut m: Self = serde_json::from_slice(&bytes).map_err(|e| Error::Manifest(e.to_string()))?;
        if m.version > MANIFEST_VERSION {
            return Err(Error::Manifest(format!("unsupported manifest version {}", m.version)));
        }
        m.index = m.segments.iter().map(|s| (s.epoch, s.sequence)).collect();
        Ok(m)
    }

    /// Missing segments collapsed into inclusive `(epoch, first, last)` ranges.
    pub fn gap_ranges(&self) -> Vec<(u32, u64, u64)> {
        let mut out: Vec<(u32, u64, u64)> = Vec::new();
        for m in &self.missing_segments {
            match out.last_mut() {
                Some((e, _, last)) if *e == m.epoch && *last + 1 == m.sequence => *last = m.sequence,
                _ => out.push((m.epoch, m.sequence, m.sequence)),
            }
        }
        out
    }

    pub fn metadata(&self) -> RecordingMetadata {
        RecordingMetadata {
            channel: self.channel.clone(),
            recording_id: self.recording_id.clone(),
            title: self.title.clone(),
            category: self.category.clone(),
            started_at: self.started_at,
            ended_at: self.ended_at,
            status: self.status,
            end_reason: self.end_reason.clone(),
            complete: self.missing_segments.is_empty() && self.status == RecordingStatus::Completed,
            quality: self.quality.clone(),
            media_type: self.media_type,
            duration_seconds: self.total_duration_seconds,
            total_bytes: self.total_bytes,
            segment_count: self.segments.len() as u64,
            missing_count: self.missing_segments.len() as u64,
            gaps: self
                .gap_ranges()
                .into_iter()
                .map(|(epoch, first, last)| GapRange { epoch, first_sequence: first, last_sequence: last })
                .collect(),
            outputs: self.outputs.clone(),
            tool_version: self.tool_version.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GapRange {
    pub epoch: u32,
    pub first_sequence: u64,
    pub last_sequence: u64,
}

/// Portable summary written to `metadata.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingMetadata {
    pub channel: String,
    pub recording_id: String,
    pub title: Option<String>,
    pub category: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub status: RecordingStatus,
    pub end_reason: Option<String>,
    /// True only when finished normally with no missing media.
    pub complete: bool,
    pub quality: Option<QualityInfo>,
    pub media_type: Option<MediaType>,
    pub duration_seconds: f64,
    pub total_bytes: u64,
    pub segment_count: u64,
    pub missing_count: u64,
    pub gaps: Vec<GapRange>,
    pub outputs: Vec<OutputRecord>,
    pub tool_version: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(seq: u64) -> JournalEntry {
        JournalEntry::Segment(SegmentRecord {
            epoch: 0,
            sequence: seq,
            filename: format!("E00-{seq:012}.ts"),
            duration: 2.0,
            size: 100,
            checksum: "c".into(),
            status: "verified".into(),
            discontinuity: false,
            init: None,
            program_date_time: None,
        })
    }

    fn missing(seq: u64) -> JournalEntry {
        JournalEntry::Missing(MissingRecord { epoch: 0, sequence: seq, reason: "r".into(), detected_at: Utc::now() })
    }

    #[test]
    fn replay_dedups_and_tracks_gaps() {
        let m = Manifest::from_entries([seg(3), seg(1), seg(1), missing(2), missing(4), missing(5), seg(6)]);
        assert_eq!(m.segments.iter().map(|s| s.sequence).collect::<Vec<_>>(), [1, 3, 6]);
        assert_eq!(m.total_bytes, 300);
        assert_eq!(m.last_media_sequence, Some(6));
        assert_eq!(m.gap_ranges(), [(0, 2, 2), (0, 4, 5)]);
        // A late recovery removes the gap.
        let m = Manifest::from_entries([missing(2), seg(2)]);
        assert!(m.missing_segments.is_empty());
    }

    #[test]
    fn manifest_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("manifest.json");
        let m = Manifest::from_entries([seg(1), seg(2)]);
        m.save(&path).unwrap();
        let back = Manifest::load(&path).unwrap();
        assert_eq!(back.segments, m.segments);
        assert!(back.contains(0, 2));
    }
}
