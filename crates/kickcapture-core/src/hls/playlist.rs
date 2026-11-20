//! Typed HLS playlist model.

use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, Clone)]
pub enum Playlist {
    Master(MasterPlaylist),
    Media(MediaPlaylist),
}

#[derive(Debug, Clone, Default)]
pub struct MasterPlaylist {
    pub variants: Vec<Variant>,
    pub renditions: Vec<Rendition>,
}

#[derive(Debug, Clone)]
pub struct Variant {
    pub uri: Url,
    pub bandwidth: Option<u64>,
    pub average_bandwidth: Option<u64>,
    pub resolution: Option<(u32, u32)>,
    pub frame_rate: Option<f64>,
    pub codecs: Option<String>,
    pub video_group: Option<String>,
    pub audio_group: Option<String>,
}

/// `#EXT-X-MEDIA` entry.
#[derive(Debug, Clone)]
pub struct Rendition {
    pub media_type: String,
    pub group_id: String,
    pub name: Option<String>,
    pub uri: Option<Url>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub length: u64,
    pub offset: u64,
}

impl ByteRange {
    /// Value for an HTTP `Range` header (inclusive end).
    pub fn header_value(&self) -> String {
        format!("bytes={}-{}", self.offset, self.offset + self.length.saturating_sub(1))
    }
}

/// `#EXT-X-MAP` initialization section (fragmented MP4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitSection {
    pub uri: Url,
    pub byte_range: Option<ByteRange>,
}

impl InitSection {
    /// Stable identifier, independent of query-string tokens that may rotate.
    pub fn id(&self) -> String {
        let mut h = blake3::Hasher::new();
        h.update(self.uri.host_str().unwrap_or_default().as_bytes());
        h.update(self.uri.path().as_bytes());
        if let Some(r) = self.byte_range {
            h.update(&r.offset.to_le_bytes());
            h.update(&r.length.to_le_bytes());
        }
        h.finalize().to_hex()[..16].to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    pub method: String,
    pub uri: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MediaSegment {
    pub sequence: u64,
    pub uri: Url,
    pub duration: f64,
    pub title: Option<String>,
    pub discontinuity: bool,
    /// Effective `EXT-X-DISCONTINUITY-SEQUENCE` for this segment.
    pub discontinuity_sequence: u64,
    pub byte_range: Option<ByteRange>,
    pub init: Option<InitSection>,
    pub key: Option<KeyInfo>,
    pub program_date_time: Option<String>,
    /// `#EXT-X-GAP`: the source declares this segment unavailable.
    pub gap: bool,
}

/// Kick low-latency `#EXT-X-PREFETCH` hint. *Not* a completed segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefetchHint {
    pub uri: Url,
    /// Sequence number the hint is expected to receive once it is published.
    pub predicted_sequence: u64,
    pub discontinuity: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MediaPlaylist {
    pub target_duration: f64,
    pub media_sequence: u64,
    pub discontinuity_sequence: u64,
    pub segments: Vec<MediaSegment>,
    pub prefetch: Vec<PrefetchHint>,
    pub end_list: bool,
    pub playlist_type: Option<String>,
    pub part_target: Option<f64>,
}

impl MediaPlaylist {
    pub fn last_sequence(&self) -> Option<u64> {
        self.segments.last().map(|s| s.sequence)
    }

    pub fn is_encrypted(&self) -> bool {
        self.segments
            .iter()
            .any(|s| s.key.as_ref().is_some_and(|k| !k.method.eq_ignore_ascii_case("NONE")))
    }

    pub fn media_type(&self) -> MediaType {
        if self.segments.iter().any(|s| s.init.is_some()) { MediaType::Fmp4 } else { MediaType::Mpegts }
    }
}

/// Container delivered by the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaType {
    Mpegts,
    Fmp4,
}

impl MediaType {
    pub fn segment_extension(self) -> &'static str {
        match self {
            Self::Mpegts => "ts",
            Self::Fmp4 => "m4s",
        }
    }

    pub fn output_extension(self) -> &'static str {
        match self {
            Self::Mpegts => "ts",
            Self::Fmp4 => "mp4",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mpegts => "MPEG-TS",
            Self::Fmp4 => "fragmented MP4",
        }
    }
}
