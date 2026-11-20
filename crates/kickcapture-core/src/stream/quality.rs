use std::fmt;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    Error, Result,
    error::RedactedUrl,
    hls::{MasterPlaylist, Variant},
};

/// One selectable rendition. The playlist URL is a credential on Kick, so
/// `Debug` redacts it.
#[derive(Clone, PartialEq)]
pub struct StreamQuality {
    pub name: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f64>,
    pub bandwidth: Option<u64>,
    pub codecs: Option<String>,
    pub playlist_url: Url,
}

impl fmt::Debug for StreamQuality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamQuality")
            .field("name", &self.name)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("frame_rate", &self.frame_rate)
            .field("bandwidth", &self.bandwidth)
            .field("playlist_url", &RedactedUrl::new(&self.playlist_url))
            .finish()
    }
}

/// Serializable, URL-free description stored in manifests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QualityInfo {
    pub name: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f64>,
    pub bandwidth: Option<u64>,
    pub codecs: Option<String>,
}

impl StreamQuality {
    pub fn info(&self) -> QualityInfo {
        QualityInfo {
            name: self.name.clone(),
            width: self.width,
            height: self.height,
            frame_rate: self.frame_rate,
            bandwidth: self.bandwidth,
            codecs: self.codecs.clone(),
        }
    }

    pub fn has_video(&self) -> bool {
        self.height.is_some()
            || self.codecs.as_deref().is_some_and(|c| {
                c.split(',').any(|c| {
                    let c = c.trim();
                    c.starts_with("avc") || c.starts_with("hvc") || c.starts_with("hev") || c.starts_with("av01")
                })
            })
    }

    /// Ordering key: video before audio, then resolution, fps, bandwidth.
    fn rank(&self) -> (bool, u32, u64, u64) {
        (
            self.has_video(),
            self.height.unwrap_or(0),
            (self.frame_rate.unwrap_or(0.0) * 1000.0) as u64,
            self.bandwidth.unwrap_or(0),
        )
    }

    /// `1920x1080 @ 60 FPS`, `audio only`, ...
    pub fn describe(&self) -> String {
        match (self.width, self.height) {
            (Some(w), Some(h)) => match self.frame_rate {
                Some(f) => format!("{w}x{h} @ {} FPS", f.round() as u32),
                None => format!("{w}x{h}"),
            },
            _ if !self.has_video() => "audio only".into(),
            _ => "unknown".into(),
        }
    }
}

fn base_name(v: &Variant, master: &MasterPlaylist) -> String {
    // Prefer the provider's own label (`#EXT-X-MEDIA NAME`), e.g. Kick/IVS "1080p60".
    if let Some(group) = &v.video_group {
        let named = master
            .renditions
            .iter()
            .filter(|r| r.media_type.eq_ignore_ascii_case("VIDEO") && &r.group_id == group)
            .find_map(|r| r.name.as_deref());
        if let Some(n) = named {
            let n = n.split([' ', '(']).next().unwrap_or(n).trim();
            if !n.is_empty() {
                return sanitize(n);
            }
        }
    }
    if let Some((_, h)) = v.resolution {
        return match v.frame_rate.map(|f| f.round() as u32) {
            Some(fps) if fps > 30 => format!("{h}p{fps}"),
            _ => format!("{h}p"),
        };
    }
    let audio_only = v
        .codecs
        .as_deref()
        .is_some_and(|c| c.split(',').all(|c| c.trim().starts_with("mp4a") || c.trim().starts_with("opus")));
    if audio_only {
        return "audio_only".into();
    }
    match v.bandwidth {
        Some(b) => format!("{}k", b / 1000),
        None => "unknown".into(),
    }
}

fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(32)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Builds the quality list, best first, with unique names.
pub fn qualities_from_master(master: &MasterPlaylist) -> Vec<StreamQuality> {
    let mut out: Vec<StreamQuality> = Vec::with_capacity(master.variants.len());
    for v in &master.variants {
        let base = base_name(v, master);
        let mut name = base.clone();
        let mut n = 1;
        while out.iter().any(|q| q.name == name) {
            n += 1;
            name = format!("{base}_alt{}", if n == 2 { String::new() } else { n.to_string() });
        }
        out.push(StreamQuality {
            name,
            width: v.resolution.map(|r| r.0),
            height: v.resolution.map(|r| r.1),
            frame_rate: v.frame_rate,
            bandwidth: v.bandwidth.or(v.average_bandwidth),
            codecs: v.codecs.clone(),
            playlist_url: v.uri.clone(),
        });
    }
    out.sort_by_key(|q| std::cmp::Reverse(q.rank()));
    out
}

/// Selects a quality from `spec`: `best`, `worst`, a name (`1080p60`), or a
/// comma separated preference list (`1080p60,720p60,best`) — the only way a
/// lower quality is ever chosen instead of the requested one.
pub fn select_quality<'a>(qualities: &'a [StreamQuality], spec: &str) -> Result<&'a StreamQuality> {
    let pick = |want: &str| -> Option<&'a StreamQuality> {
        let video: Vec<&StreamQuality> = qualities.iter().filter(|q| q.has_video()).collect();
        let pool: Vec<&StreamQuality> = if video.is_empty() { qualities.iter().collect() } else { video };
        match want {
            "best" | "source" => pool.into_iter().max_by(|a, b| a.rank().cmp(&b.rank())),
            "worst" => pool.into_iter().min_by(|a, b| a.rank().cmp(&b.rank())),
            name => qualities.iter().find(|q| q.name.eq_ignore_ascii_case(name)),
        }
    };
    let wants: Vec<String> =
        spec.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();
    if wants.is_empty() {
        return Err(Error::Config("empty quality selector".into()));
    }
    for want in &wants {
        if let Some(q) = pick(want) {
            return Ok(q);
        }
    }
    Err(Error::NoAvailableQuality {
        requested: spec.to_owned(),
        available: qualities.iter().map(|q| q.name.as_str()).collect::<Vec<_>>().join(", "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hls::{Playlist, parse};

    fn qualities() -> Vec<StreamQuality> {
        let base = Url::parse("https://cdn.example.com/master.m3u8").unwrap();
        let Playlist::Master(m) = parse(include_str!("../../tests/fixtures/master.m3u8"), &base).unwrap()
        else {
            panic!()
        };
        qualities_from_master(&m)
    }

    #[test]
    fn names_and_order() {
        let names: Vec<_> = qualities().into_iter().map(|q| q.name).collect();
        assert_eq!(names, ["1080p60", "720p60", "480p30", "360p", "audio_only"]);
    }

    #[test]
    fn selection() {
        let q = qualities();
        assert_eq!(select_quality(&q, "best").unwrap().name, "1080p60");
        assert_eq!(select_quality(&q, "worst").unwrap().name, "360p");
        assert_eq!(select_quality(&q, "720P60").unwrap().name, "720p60");
        assert_eq!(select_quality(&q, "audio_only").unwrap().name, "audio_only");
        assert_eq!(select_quality(&q, "1440p60,720p60").unwrap().name, "720p60");
        // No silent downgrade.
        assert!(matches!(select_quality(&q, "1440p60"), Err(Error::NoAvailableQuality { .. })));
    }

    #[test]
    fn debug_redacts_url() {
        let mut q = qualities().remove(0);
        q.playlist_url = Url::parse("https://h/a/very-long-signed-token-value-xyz.m3u8?sig=1").unwrap();
        let dbg = format!("{q:?}");
        assert!(!dbg.contains("sig=1") && !dbg.contains("signed-token-value"));
    }
}
