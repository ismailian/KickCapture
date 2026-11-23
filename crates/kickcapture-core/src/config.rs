//! Application configuration (`config.toml`). Every field has a default so
//! the file is optional; command line arguments override it.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub general: GeneralSettings,
    pub recording: RecordingSettings,
    pub network: NetworkSettings,
    pub storage: StorageSettings,
    pub youtube: YoutubeSettings,
    pub openai: OpenAiSettings,
    pub transcription: TranscriptionSettings,
    pub highlights: HighlightSettings,
    pub render: RenderSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralSettings {
    pub output_directory: PathBuf,
    pub log_level: String,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self { output_directory: PathBuf::from("./recordings"), log_level: "info".into() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ContainerPreference {
    /// Use whatever the source delivers (MPEG-TS or fragmented MP4).
    #[default]
    Auto,
    /// Require MPEG-TS; fail if the source is fMP4.
    Ts,
    /// Require fragmented MP4; fail if the source is MPEG-TS.
    Mp4,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecordingSettings {
    /// `best`, `worst`, a name such as `1080p60`, or a comma separated
    /// preference list (`1080p60,720p60`) which is an *explicit* fallback.
    pub default_quality: String,
    pub container: ContainerPreference,
    pub segment_concurrency: usize,
    pub max_retries: u32,
    /// Download Kick `EXT-X-PREFETCH` segments ahead of time.
    pub low_latency: bool,
    /// How long a failed-but-still-listed segment keeps being retried.
    pub missing_recovery_window_seconds: u64,
    /// Seconds allowed for in-flight downloads after a stop request.
    pub shutdown_grace_seconds: u64,
    /// Consecutive playlist failures (offline/404) before the stream is
    /// considered ended.
    pub offline_grace_seconds: u64,
    /// Start this many segments behind the live edge. `None` captures the
    /// whole backlog the playlist still offers (usually ~30 s on Kick).
    pub live_edge: Option<u32>,
    /// Record the channel's chat into `chat.ndjson` (Kick channels only).
    /// Clip detection uses it to find the moments viewers reacted to.
    pub capture_chat: bool,
}

impl Default for RecordingSettings {
    fn default() -> Self {
        Self {
            default_quality: "best".into(),
            container: ContainerPreference::Auto,
            segment_concurrency: 3,
            max_retries: 8,
            low_latency: false,
            missing_recovery_window_seconds: 60,
            shutdown_grace_seconds: 20,
            offline_grace_seconds: 90,
            live_edge: None,
            capture_chat: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkSettings {
    pub connect_timeout_seconds: u64,
    pub request_timeout_seconds: u64,
    pub initial_retry_delay_ms: u64,
    pub max_retry_delay_seconds: u64,
    /// Overrides the default browser-like user agent.
    pub user_agent: Option<String>,
    /// Upper bound for playlist / API bodies (memory safety).
    pub max_playlist_bytes: u64,
    /// Upper bound for a single media segment (disk safety).
    pub max_segment_bytes: u64,
    /// Allow plain `http://` media URLs. Off by default; an `https` master
    /// never accepts `http` children regardless (no downgrade).
    pub allow_insecure_http: bool,
}

impl Default for NetworkSettings {
    fn default() -> Self {
        Self {
            connect_timeout_seconds: 15,
            request_timeout_seconds: 60,
            initial_retry_delay_ms: 1000,
            max_retry_delay_seconds: 30,
            user_agent: None,
            max_playlist_bytes: 4 * 1024 * 1024,
            max_segment_bytes: 512 * 1024 * 1024,
            allow_insecure_http: false,
        }
    }
}

impl NetworkSettings {
    pub fn connect_timeout(&self) -> Duration {
        Duration::from_secs(self.connect_timeout_seconds)
    }
    pub fn request_timeout(&self) -> Duration {
        Duration::from_secs(self.request_timeout_seconds)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageSettings {
    /// Keep the per-segment files after a verified assembly.
    pub preserve_segments: bool,
    pub verify_checksums: bool,
    pub resume_interrupted_recordings: bool,
    /// fsync every segment before it is journaled (durability over speed).
    pub fsync_segments: bool,
    /// Stop recording cleanly when free space on the output volume drops
    /// below this (e.g. `"1GB"`, `"500MiB"`; `"0"` disables the guard).
    pub min_free_space: String,
    /// Build `recording.ts` while recording (MPEG-TS sources). Stopping is
    /// then instant, and with `preserve_segments = false` each segment file
    /// is deleted once it is safely in the output.
    pub live_assembly: bool,
}

impl Default for StorageSettings {
    fn default() -> Self {
        Self {
            preserve_segments: true,
            verify_checksums: true,
            resume_interrupted_recordings: true,
            fsync_segments: true,
            min_free_space: "1GB".into(),
            live_assembly: true,
        }
    }
}

impl StorageSettings {
    /// Parsed `min_free_space` in bytes (`0` = disabled).
    pub fn min_free_bytes(&self) -> Result<u64> {
        if self.min_free_space.trim() == "0" {
            return Ok(0);
        }
        crate::util::parse_size(&self.min_free_space)
    }
}

/// Who can see an uploaded video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Privacy {
    #[default]
    Private,
    Unlisted,
    Public,
}

impl Privacy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Unlisted => "unlisted",
            Self::Public => "public",
        }
    }
}

impl std::str::FromStr for Privacy {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "private" => Ok(Self::Private),
            "unlisted" => Ok(Self::Unlisted),
            "public" => Ok(Self::Public),
            other => Err(Error::Config(format!("unknown privacy `{other}` (private, unlisted, public)"))),
        }
    }
}

/// YouTube publishing. Publishing is always started by you
/// (`kickcapture publish <recording or clip>`), never automatically.
///
/// Uploading needs an OAuth client of type "Desktop app" from your own
/// Google Cloud project with the YouTube Data API v3 enabled. The client id
/// and secret can also come from `KICKCAPTURE_YOUTUBE_CLIENT_ID` and
/// `KICKCAPTURE_YOUTUBE_CLIENT_SECRET`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct YoutubeSettings {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    /// Also upload recordings with missing segments or that were interrupted.
    pub upload_incomplete: bool,
    pub privacy: Privacy,
    /// Placeholders: `{channel}`, `{title}`, `{category}`, `{date}`, `{time}`.
    pub title_template: String,
    pub description_template: String,
    /// Templates for clips: also `{clip}` (the number, e.g. `03`),
    /// `{headline}` (your title from the review page, else the model's, else
    /// `{title} (clip NN)`) and `{summary}` (the model's one-line summary).
    pub clip_title_template: String,
    pub clip_description_template: String,
    /// Add `#Shorts` to the description of vertical uploads (short.mp4).
    pub shorts_hashtag: bool,
    pub tags: Vec<String>,
    /// YouTube video category (20 = Gaming, 22 = People & Blogs, 24 = Entertainment).
    pub category_id: String,
    pub made_for_kids: bool,
    /// Notify channel subscribers about the upload (public videos only).
    pub notify_subscribers: bool,
    /// Size of each upload request, e.g. `"16MiB"` (rounded to 256 KiB).
    pub chunk_size: String,
}

impl Default for YoutubeSettings {
    fn default() -> Self {
        Self {
            client_id: None,
            client_secret: None,
            upload_incomplete: false,
            privacy: Privacy::Private,
            title_template: "{channel} - {title} ({date})".into(),
            description_template: "Livestream by {channel}, recorded on {date} at {time} UTC.
Category: {category}"
                .into(),
            clip_title_template: "{headline} | {channel}".into(),
            clip_description_template: "{summary}

Clip from {channel}'s livestream on {date}.
Category: {category}"
                .into(),
            shorts_hashtag: true,
            tags: Vec::new(),
            category_id: "20".into(),
            made_for_kids: false,
            notify_subscribers: false,
            chunk_size: "16MiB".into(),
        }
    }
}

/// The OpenAI API, used for transcription and for finding moments.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpenAiSettings {
    /// Prefer the `OPENAI_API_KEY` environment variable over storing it here.
    pub api_key: Option<String>,
    /// OpenAI-compatible API base URL.
    pub api_base: String,
}

impl Default for OpenAiSettings {
    fn default() -> Self {
        Self { api_key: None, api_base: "https://api.openai.com/v1/".into() }
    }
}

impl OpenAiSettings {
    /// `OPENAI_API_KEY` from the environment, else the config value.
    pub fn api_key(&self) -> Option<String> {
        std::env::var("OPENAI_API_KEY")
            .ok()
            .or_else(|| self.api_key.clone())
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty())
    }
}

/// Transcription with the OpenAI API (`kickcapture transcribe`): clips, or
/// whole streams in chunks (`--full`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TranscriptionSettings {
    /// `whisper-1` returns phrase and word timestamps (subtitles, cut
    /// snapping); `gpt-transcribe` / `gpt-4o-transcribe` /
    /// `gpt-4o-mini-transcribe` return text only.
    pub model: String,
    /// ISO-639-1 language code (`en`); unset = detect.
    pub language: Option<String>,
    /// Seconds of audio around a clip sent along, so cut-off sentences can
    /// be completed (timestamp models only).
    pub context_seconds: u64,
    /// Move clip cuts out to sentence boundaries (timestamp models only).
    pub snap_to_sentences: bool,
    /// Whole-stream transcription: longest chunk for timestamp models, in
    /// minutes (1-12; the API takes at most 25 MB, about 13 minutes).
    pub chunk_minutes: u64,
    /// Whole-stream transcription with text-only models: longest piece in
    /// seconds (5-120; at most 15 is used). Pieces are cut at pauses and
    /// each one's text is timed by the piece, which gives those models a
    /// timeline (subtitles with estimated word times).
    pub text_chunk_seconds: u64,
    /// Chunks transcribed at the same time (1-8).
    pub concurrency: usize,
}

impl Default for TranscriptionSettings {
    fn default() -> Self {
        Self {
            model: "whisper-1".into(),
            language: None,
            context_seconds: 8,
            snap_to_sentences: true,
            chunk_minutes: 10,
            text_chunk_seconds: 12,
            concurrency: 3,
        }
    }
}

/// Finding moments with a language model (`kickcapture clips --ai`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HighlightSettings {
    /// OpenAI model that reads the transcript (Responses API with
    /// structured outputs), e.g. `gpt-6.2-sol` (balanced), `gpt-6-luna`
    /// (cheapest), `gpt-6.2-astra` (best).
    pub model: String,
    /// `none`, `low`, `medium`, `high`, ...; empty for models without reasoning.
    pub reasoning_effort: String,
    /// Minutes of stream per request (3-60); sections overlap by a minute.
    pub section_minutes: u64,
    /// Requests at the same time (1-8).
    pub concurrency: usize,
    /// Default number of clips per hour of stream with `--ai`.
    pub clips_per_hour: f64,
    /// Output limit per request, reasoning included.
    pub max_output_tokens: u32,
}

impl Default for HighlightSettings {
    fn default() -> Self {
        Self {
            model: "gpt-6.2-sol".into(),
            reasoning_effort: "medium".into(),
            section_minutes: 15,
            concurrency: 3,
            clips_per_hour: 8.0,
            max_output_tokens: 16_000,
        }
    }
}

/// Rendering clips with FFmpeg (`kickcapture render`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RenderSettings {
    /// Path of the `ffmpeg` executable (default: from the PATH).
    pub ffmpeg: Option<PathBuf>,
    /// `short` (9:16, 1080x1920), `wide` (16:9 with captions) or `both`.
    pub format: String,
    /// 9:16 layout: `blur` (whole frame over a blurred copy; works for any
    /// stream), `crop` (a full-height slice), or `split` (facecam on top of
    /// the gameplay; needs `facecam`, per channel below).
    pub layout: String,
    /// Burn in captions (needs a transcript with timestamps).
    pub captions: bool,
    /// Show the AI hook as text at the top for the first seconds (0 = off).
    pub hook_seconds: f64,
    /// libx264 quality (lower = better, 18-23 typical) and speed preset.
    pub crf: u8,
    pub preset: String,
    pub caption_font: String,
    /// Caption size in pixels of the output (0 = automatic).
    pub caption_size: u32,
    pub text_color: String,
    /// The word being spoken.
    pub highlight_color: String,
    pub outline_color: String,
    pub uppercase: bool,
    /// Most words on screen at once (1-8).
    pub words_per_caption: usize,
    /// Per channel (Kick slug): `[render.channels.xqc]`.
    pub channels: std::collections::BTreeMap<String, ChannelRender>,
}

/// A channel's own 9:16 framing. Regions are `x,y,w,h` as fractions of the
/// 16:9 frame, e.g. a facecam in the top-right corner: `0.75,0,0.25,0.33`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChannelRender {
    pub layout: Option<String>,
    pub facecam: Option<String>,
    /// Default: the middle of the frame, full height.
    pub gameplay: Option<String>,
    /// Facecam share of the 9:16 height (0.15-0.6, default 0.4).
    pub facecam_height: Option<f64>,
    /// `crop` layout: where the slice sits (0 left, 0.5 centre, 1 right).
    pub crop_x: Option<f64>,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            ffmpeg: None,
            format: "short".into(),
            layout: "blur".into(),
            captions: true,
            hook_seconds: 3.0,
            crf: 20,
            preset: "medium".into(),
            caption_font: "Arial".into(),
            caption_size: 0,
            text_color: "#FFFFFF".into(),
            highlight_color: "#FFD400".into(),
            outline_color: "#000000".into(),
            uppercase: true,
            words_per_caption: 3,
            channels: std::collections::BTreeMap::new(),
        }
    }
}

pub const RENDER_FORMATS: &[&str] = &["short", "wide", "both"];
pub const RENDER_LAYOUTS: &[&str] = &["blur", "crop", "split"];

fn is_hex_color(s: &str) -> bool {
    s.strip_prefix('#').is_some_and(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Upload chunks must be multiples of 256 KiB.
pub const UPLOAD_CHUNK_ALIGN: u64 = 256 * 1024;

impl YoutubeSettings {
    /// Parsed `chunk_size`, rounded up to a multiple of 256 KiB.
    pub fn chunk_bytes(&self) -> Result<u64> {
        let n = crate::util::parse_size(&self.chunk_size)?;
        if !(UPLOAD_CHUNK_ALIGN..=1024 * 1024 * 1024).contains(&n) {
            return Err(Error::Config("youtube.chunk_size must be between 256KiB and 1GiB".into()));
        }
        Ok(n.div_ceil(UPLOAD_CHUNK_ALIGN) * UPLOAD_CHUNK_ALIGN)
    }

    /// Client id/secret from the config file, overridden by the environment.
    pub fn client_credentials(&self) -> Option<(String, String)> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let id = env("KICKCAPTURE_YOUTUBE_CLIENT_ID").or_else(|| self.client_id.clone())?;
        let secret = env("KICKCAPTURE_YOUTUBE_CLIENT_SECRET").or_else(|| self.client_secret.clone())?;
        Some((id.trim().to_owned(), secret.trim().to_owned()))
    }
}

impl Settings {
    /// `<config dir>/kickcapture/config.toml` (e.g. `~/.config/...` on Linux,
    /// `%APPDATA%\...` on Windows).
    pub fn default_path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("kickcapture").join("config.toml"))
    }

    /// Loads `path` if given, otherwise the default location if it exists,
    /// otherwise built-in defaults.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let (path, required) = match path {
            Some(p) => (Some(p.to_path_buf()), true),
            None => (Self::default_path(), false),
        };
        let Some(path) = path else { return Ok(Self::default()) };
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => {
                return Ok(Self::default());
            }
            Err(e) => return Err(Error::io(format!("reading {}", path.display()), e)),
        };
        let settings: Self = toml::from_str(&text)
            .map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn validate(&self) -> Result<()> {
        let r = &self.recording;
        if !(1..=32).contains(&r.segment_concurrency) {
            return Err(Error::Config("recording.segment_concurrency must be 1..=32".into()));
        }
        if r.max_retries > 100 {
            return Err(Error::Config("recording.max_retries must be <= 100".into()));
        }
        let n = &self.network;
        if n.connect_timeout_seconds == 0 || n.request_timeout_seconds == 0 {
            return Err(Error::Config("network timeouts must be > 0".into()));
        }
        if n.max_playlist_bytes < 1024 || n.max_segment_bytes < 1024 {
            return Err(Error::Config("network size limits are too small".into()));
        }
        if r.live_edge == Some(0) {
            return Err(Error::Config("recording.live_edge must be at least 1".into()));
        }
        self.storage
            .min_free_bytes()
            .map_err(|_| Error::Config(format!("invalid storage.min_free_space `{}`", self.storage.min_free_space)))?;
        self.youtube.chunk_bytes().map_err(|e| match e {
            Error::Config(m) => Error::Config(m),
            _ => Error::Config(format!("invalid youtube.chunk_size `{}`", self.youtube.chunk_size)),
        })?;
        let t = &self.transcription;
        if t.model.trim().is_empty() {
            return Err(Error::Config("transcription.model must not be empty".into()));
        }
        if t.context_seconds > 30 {
            return Err(Error::Config("transcription.context_seconds must be <= 30".into()));
        }
        if t.language.as_deref().is_some_and(|l| l.len() != 2 || !l.bytes().all(|b| b.is_ascii_lowercase())) {
            return Err(Error::Config("transcription.language must be an ISO-639-1 code such as `en`".into()));
        }
        if !(1..=12).contains(&t.chunk_minutes) {
            return Err(Error::Config("transcription.chunk_minutes must be 1..=12".into()));
        }
        if !(5..=120).contains(&t.text_chunk_seconds) {
            return Err(Error::Config("transcription.text_chunk_seconds must be 5..=120".into()));
        }
        if !(1..=8).contains(&t.concurrency) {
            return Err(Error::Config("transcription.concurrency must be 1..=8".into()));
        }
        let h = &self.highlights;
        if h.model.trim().is_empty() {
            return Err(Error::Config("highlights.model must not be empty".into()));
        }
        if !(3..=60).contains(&h.section_minutes) {
            return Err(Error::Config("highlights.section_minutes must be 3..=60".into()));
        }
        if !(1..=8).contains(&h.concurrency) {
            return Err(Error::Config("highlights.concurrency must be 1..=8".into()));
        }
        if !(h.clips_per_hour > 0.0 && h.clips_per_hour <= 60.0) {
            return Err(Error::Config("highlights.clips_per_hour must be in (0, 60]".into()));
        }
        if !(1000..=128_000).contains(&h.max_output_tokens) {
            return Err(Error::Config("highlights.max_output_tokens must be 1000..=128000".into()));
        }
        let rd = &self.render;
        if !RENDER_FORMATS.contains(&rd.format.as_str()) {
            return Err(Error::Config("render.format must be short, wide or both".into()));
        }
        for layout in std::iter::once(&rd.layout).chain(rd.channels.values().filter_map(|c| c.layout.as_ref())) {
            if !RENDER_LAYOUTS.contains(&layout.as_str()) {
                return Err(Error::Config(format!("unknown render layout `{layout}` (blur, crop, split)")));
            }
        }
        if rd.crf > 51 || rd.preset.trim().is_empty() {
            return Err(Error::Config("render.crf must be 0..=51 and render.preset set".into()));
        }
        if ![&rd.text_color, &rd.highlight_color, &rd.outline_color].iter().all(|c| is_hex_color(c)) {
            return Err(Error::Config("render colours must be #RRGGBB".into()));
        }
        if !(1..=8).contains(&rd.words_per_caption) || !(0.0..=10.0).contains(&rd.hook_seconds) {
            return Err(Error::Config("render.words_per_caption must be 1..=8 and hook_seconds 0..=10".into()));
        }
        for (name, c) in &rd.channels {
            if c.layout.as_deref() == Some("split") && c.facecam.is_none() {
                return Err(Error::Config(format!("render.channels.{name}: the split layout needs `facecam = \"x,y,w,h\"`")));
            }
            if c.facecam_height.is_some_and(|h| !(0.15..=0.6).contains(&h)) || c.crop_x.is_some_and(|x| !(0.0..=1.0).contains(&x)) {
                return Err(Error::Config(format!("render.channels.{name}: facecam_height must be 0.15-0.6, crop_x 0-1")));
            }
        }
        match url::Url::parse(&self.openai.api_base) {
            Ok(u) if u.scheme() == "https" || matches!(u.host_str(), Some("127.0.0.1" | "localhost")) => {}
            _ => return Err(Error::Config("openai.api_base must be an https URL".into())),
        }
        if self.youtube.category_id.is_empty() || !self.youtube.category_id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Config("youtube.category_id must be a numeric YouTube category id".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_readme_example() {
        let text = r#"
[general]
output_directory = "./recordings"
log_level = "info"

[recording]
default_quality = "best"
container = "ts"
segment_concurrency = 3
max_retries = 8

[network]
connect_timeout_seconds = 15
request_timeout_seconds = 60
max_retry_delay_seconds = 30

[storage]
preserve_segments = true
verify_checksums = true
resume_interrupted_recordings = true
"#;
        let s: Settings = toml::from_str(text).unwrap();
        s.validate().unwrap();
        assert_eq!(s.recording.container, ContainerPreference::Ts);
        assert_eq!(s.network.max_retry_delay_seconds, 30);
    }

    #[test]
    fn rejects_unknown_keys_and_bad_values() {
        assert!(toml::from_str::<Settings>("[general]\nbogus = 1").is_err());
        let mut s = Settings::default();
        s.recording.segment_concurrency = 0;
        assert!(s.validate().is_err());
    }

    #[test]
    fn youtube_section_parses_and_validates() {
        let s: Settings = toml::from_str("[youtube]
privacy = \"unlisted\"
chunk_size = \"5MB\"
tags = [\"kick\"]").unwrap();
        s.validate().unwrap();
        assert_eq!(s.youtube.privacy, Privacy::Unlisted);
        // 5 MB rounds up to the next 256 KiB multiple.
        assert_eq!(s.youtube.chunk_bytes().unwrap(), 5_242_880);
        assert_eq!(s.youtube.chunk_bytes().unwrap() % UPLOAD_CHUNK_ALIGN, 0);
        let mut bad = Settings::default();
        bad.youtube.chunk_size = "1KiB".into();
        assert!(bad.validate().is_err());
        bad = Settings::default();
        bad.youtube.category_id = "gaming".into();
        assert!(bad.validate().is_err());
        assert!(toml::from_str::<Settings>("[youtube]
privacy = \"secret\"").is_err());
        assert_eq!("Public".parse::<Privacy>().unwrap(), Privacy::Public);
    }

    #[test]
    fn ai_and_render_sections_parse_and_validate() {
        let s: Settings = toml::from_str(
            "[openai]
api_base = \"https://api.openai.com/v1/\"
             [highlights]
model = \"gpt-6-luna\"
reasoning_effort = \"\"
             [render]
layout = \"crop\"
             [render.channels.xqc]
layout = \"split\"
facecam = \"0.75,0,0.25,0.33\"
facecam_height = 0.35
",
        )
        .unwrap();
        s.validate().unwrap();
        assert_eq!(s.highlights.model, "gpt-6-luna");
        assert_eq!(s.render.channels["xqc"].facecam.as_deref(), Some("0.75,0,0.25,0.33"));
        let bad = |f: &dyn Fn(&mut Settings)| {
            let mut s = Settings::default();
            f(&mut s);
            s.validate().is_err()
        };
        assert!(bad(&|s| s.render.layout = "zoom".into()));
        assert!(bad(&|s| s.render.highlight_color = "yellow".into()));
        assert!(bad(&|s| {
            s.render.channels.insert("x".into(), ChannelRender { layout: Some("split".into()), ..ChannelRender::default() });
        }));
        assert!(bad(&|s| s.highlights.section_minutes = 1));
        assert!(bad(&|s| s.openai.api_base = "http://api.openai.com/v1/".into()));
        assert!(bad(&|s| s.transcription.chunk_minutes = 20));
        assert!(toml::from_str::<Settings>("[transcription]
api_key = \"sk\"").is_err(), "the key moved to [openai]");
    }
}
