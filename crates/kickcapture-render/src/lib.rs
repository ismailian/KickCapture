//! Rendering clips with FFmpeg: burned-in captions and vertical 9:16
//! layouts for YouTube Shorts / TikTok / Reels.
//!
//! Recording and cutting stay FFmpeg-free; only this final step decodes and
//! re-encodes video, so it needs `ffmpeg` (with libass and libx264, as in the
//! usual builds) on the PATH or configured.
//!
//! ```text
//! captions  words -> ASS subtitles, a few words at a time, the spoken word highlighted
//! layout    16:9 (wide), or 9:16: blurred background, centre crop, or facecam over gameplay
//! render    one FFmpeg run: filter graph + libx264/AAC MP4, progress, cancellation
//! ```

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations, rust_2018_idioms)]

pub mod captions;

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio_util::sync::CancellationToken;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "FFmpeg was not found: install it (https://ffmpeg.org/download.html) and put it on the PATH, or set render.ffmpeg in the config"
    )]
    NotFound,

    #[error("FFmpeg failed: {0}")]
    Failed(String),

    #[error("invalid render settings: {0}")]
    Invalid(String),

    #[error("I/O error while {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    #[error("rendering cancelled")]
    Cancelled,
}

fn io(context: impl Into<String>, source: std::io::Error) -> Error {
    Error::Io { context: context.into(), source }
}

/// A usable FFmpeg executable.
#[derive(Debug, Clone)]
pub struct Ffmpeg {
    pub path: PathBuf,
    /// First line of `ffmpeg -version`.
    pub version: String,
}

impl Ffmpeg {
    /// `configured`, else `ffmpeg` from the PATH; checked by running it.
    pub async fn locate(configured: Option<&Path>) -> Result<Self> {
        let path = configured.map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("ffmpeg"));
        let out = command(&path)
            .args(["-hide_banner", "-version"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|_| Error::NotFound)?;
        if !out.status.success() {
            return Err(Error::NotFound);
        }
        let version = String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("ffmpeg").to_owned();
        Ok(Self { path, version })
    }
}

/// A region of the source frame, as fractions of its width and height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    /// `x,y,w,h` (fractions 0-1).
    pub fn parse(s: &str) -> Result<Self> {
        let v: Vec<f64> = s.split(',').map(|p| p.trim().parse::<f64>()).collect::<std::result::Result<_, _>>().map_err(|_| {
            Error::Invalid(format!("`{s}` is not x,y,w,h (fractions of the frame, e.g. 0.75,0,0.25,0.3)"))
        })?;
        let r = match v[..] {
            [x, y, w, h] => Self { x, y, w, h },
            _ => return Err(Error::Invalid(format!("`{s}` needs four numbers: x,y,w,h"))),
        };
        let ok = [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            && r.w >= 0.05
            && r.h >= 0.05
            && r.x + r.w <= 1.0 + 1e-9
            && r.y + r.h <= 1.0 + 1e-9;
        if !ok {
            return Err(Error::Invalid(format!("`{s}` must lie inside the frame (fractions 0-1, at least 0.05 wide/high)")));
        }
        Ok(r)
    }

    fn crop(&self) -> String {
        format!("crop=w=iw*{:.4}:h=ih*{:.4}:x=iw*{:.4}:y=ih*{:.4}", self.w, self.h, self.x, self.y)
    }
}

/// How the clip is framed.
#[derive(Debug, Clone, PartialEq)]
pub enum Layout {
    /// The original 16:9 frame (captions burned in).
    Wide,
    /// 9:16: the whole frame centred over a blurred, zoomed copy of itself.
    /// Works for every stream.
    Blur,
    /// 9:16: a full-height slice of the frame; `x` = where the slice sits
    /// (0 = left edge, 0.5 = centre, 1 = right edge).
    Crop { x: f64 },
    /// 9:16: the facecam on top, the gameplay below. `top` = the facecam's
    /// share of the height.
    Split { facecam: Rect, gameplay: Rect, top: f64 },
}

impl Layout {
    pub fn is_vertical(&self) -> bool {
        !matches!(self, Self::Wide)
    }

    /// Output frame size.
    pub fn size(&self) -> (u32, u32) {
        if self.is_vertical() { (1080, 1920) } else { (1920, 1080) }
    }

    /// Where captions sit: distance of their bottom from the frame bottom.
    pub fn caption_margin(&self) -> u32 {
        match self {
            Self::Wide => 90,
            // Under the centred 16:9 picture.
            Self::Blur => 500,
            Self::Crop { .. } => 420,
            // Just below the seam, over the top of the gameplay.
            Self::Split { top, .. } => (1920.0 * (1.0 - top) - 260.0).clamp(200.0, 1500.0) as u32,
        }
    }

    /// The filter graph from `[0:v]` to `[v]`.
    pub fn filter(&self, captions: Option<&str>) -> String {
        let (w, h) = self.size();
        let base = match self {
            Self::Wide => format!("[0:v]scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1[base]"),
            Self::Blur => format!(
                "[0:v]split=2[bgsrc][fgsrc];\
                 [bgsrc]scale=270:480:force_original_aspect_ratio=increase,crop=270:480,boxblur=10:2,scale={w}:{h},setsar=1[bg];\
                 [fgsrc]scale={w}:-2,setsar=1[fg];\
                 [bg][fg]overlay=(W-w)/2:(H-h)/2[base]"
            ),
            Self::Crop { x } => format!(
                "[0:v]crop=w='min(iw,ih*9/16)':h=ih:x='(iw-min(iw,ih*9/16))*{:.4}':y=0,scale={w}:{h},setsar=1[base]",
                x.clamp(0.0, 1.0)
            ),
            Self::Split { facecam, gameplay, top } => {
                let th = even((f64::from(h) * top.clamp(0.15, 0.6)).round() as u32);
                let bh = h - th;
                format!(
                    "[0:v]split=2[cam][game];\
                     [cam]{},scale={w}:{th}:force_original_aspect_ratio=increase,crop={w}:{th},setsar=1[top];\
                     [game]{},scale={w}:{bh}:force_original_aspect_ratio=increase,crop={w}:{bh},setsar=1[bottom];\
                     [top][bottom]vstack=inputs=2[base]",
                    facecam.crop(),
                    gameplay.crop()
                )
            }
        };
        match captions {
            Some(file) => format!("{base};[base]ass={}[v]", escape_filter_path(file)),
            None => format!("{base};[base]null[v]"),
        }
    }
}

fn even(v: u32) -> u32 {
    v & !1
}

/// A file name inside a filter argument: `\`, `:` and `'` are special.
fn escape_filter_path(p: &str) -> String {
    let mut out = String::from("'");
    for c in p.chars() {
        match c {
            '\'' => out.push_str("'\\''"),
            c => out.push(c),
        }
    }
    // Inside quotes `:` and `\` are literal.
    out.push('\'');
    out
}

/// Encoder settings.
#[derive(Debug, Clone)]
pub struct Encoding {
    /// libx264 constant rate factor (lower = better; 18-23 is typical).
    pub crf: u8,
    /// libx264 preset (`veryfast` ... `slow`).
    pub preset: String,
    pub audio_bitrate_kbps: u32,
}

impl Default for Encoding {
    fn default() -> Self {
        Self { crf: 20, preset: "medium".into(), audio_bitrate_kbps: 160 }
    }
}

/// One render: `input` (a clip.ts) -> `output` (.mp4).
#[derive(Debug, Clone)]
pub struct RenderJob {
    /// Working directory: input, captions and output are relative to it,
    /// which keeps paths out of the filter graph.
    pub dir: PathBuf,
    pub input: String,
    /// The ASS file, if captions are burned in.
    pub captions: Option<String>,
    pub output: String,
    pub layout: Layout,
    pub encoding: Encoding,
    /// Seconds of media, for progress.
    pub duration: f64,
}

impl RenderJob {
    /// FFmpeg's arguments; the output goes to a temporary name first.
    pub fn args(&self) -> Vec<String> {
        let e = &self.encoding;
        [
            "-hide_banner", "-nostdin", "-y", "-loglevel", "error", "-progress", "pipe:1", "-nostats", "-i", &self.input,
            "-filter_complex", &self.layout.filter(self.captions.as_deref()),
            "-map", "[v]", "-map", "0:a:0?",
            "-c:v", "libx264", "-preset", &e.preset, "-crf", &e.crf.to_string(), "-pix_fmt", "yuv420p", "-profile:v", "high",
            "-c:a", "aac", "-b:a", &format!("{}k", e.audio_bitrate_kbps), "-ar", "48000",
            "-movflags", "+faststart", "-f", "mp4", &tmp_name(&self.output),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }
}

fn tmp_name(output: &str) -> String {
    format!("{output}.tmp")
}

/// Runs `job`, reporting progress (0-1). The output appears only when FFmpeg
/// succeeded; a failed or cancelled run leaves nothing behind.
pub async fn render(ffmpeg: &Ffmpeg, job: &RenderJob, on_progress: &(dyn Fn(f64) + Send + Sync), cancel: &CancellationToken) -> Result<()> {
    if let Some(c) = &job.captions
        && !job.dir.join(c).is_file()
    {
        return Err(Error::Invalid(format!("missing caption file {c}")));
    }
    let tmp = job.dir.join(tmp_name(&job.output));
    let mut child = command(&ffmpeg.path)
        .args(job.args())
        .current_dir(&job.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| io("starting FFmpeg", e))?;
    let stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");
    let err_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s).await;
        s
    });
    let mut lines = BufReader::new(stdout).lines();
    let duration = job.duration.max(0.1);
    let status = loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let _ = child.kill().await;
                let _ = std::fs::remove_file(&tmp);
                return Err(Error::Cancelled);
            }
            line = lines.next_line() => match line {
                Ok(Some(l)) => {
                    if let Some(us) = l.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<f64>().ok()) {
                        on_progress((us / 1e6 / duration).clamp(0.0, 1.0));
                    }
                }
                _ => break child.wait().await.map_err(|e| io("waiting for FFmpeg", e))?,
            }
        }
    };
    let errors = tokio::time::timeout(Duration::from_secs(5), err_task).await.ok().and_then(|r| r.ok()).unwrap_or_default();
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        let tail: Vec<&str> = errors.lines().filter(|l| !l.trim().is_empty()).collect();
        let msg = tail[tail.len().saturating_sub(3)..].join(" / ");
        return Err(Error::Failed(if msg.is_empty() { format!("exit status {status}") } else { msg }));
    }
    on_progress(1.0);
    let out = job.dir.join(&job.output);
    std::fs::rename(&tmp, &out).map_err(|e| io(format!("creating {}", out.display()), e))
}

/// Copies `input` (MPEG-TS) into an MP4 `output` in `dir` without
/// re-encoding (fast; browsers play MP4 but not TS). Written to a temporary
/// file first.
pub async fn remux_to_mp4(ffmpeg: &Ffmpeg, dir: &Path, input: &str, output: &str) -> Result<()> {
    let tmp = tmp_name(output);
    let out = command(&ffmpeg.path)
        .args(["-hide_banner", "-nostdin", "-y", "-loglevel", "error", "-i", input, "-map", "0:v:0?", "-map", "0:a:0?"])
        .args(["-c", "copy", "-movflags", "+faststart", "-f", "mp4", &tmp])
        .current_dir(dir)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| io("starting FFmpeg", e))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(dir.join(&tmp));
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(Error::Failed(err.lines().last().unwrap_or("remux failed").to_owned()));
    }
    std::fs::rename(dir.join(&tmp), dir.join(output)).map_err(|e| io(format!("creating {output}"), e))
}


/// FFmpeg as a background process: no console window on Windows (a GUI
/// app has none to share, so Windows would open one per run).
fn command(path: &std::path::Path) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut c = tokio::process::Command::new(path);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects_are_checked() {
        assert_eq!(Rect::parse("0.75, 0, 0.25, 0.3").unwrap(), Rect { x: 0.75, y: 0.0, w: 0.25, h: 0.3 });
        assert!(Rect::parse("0.8,0,0.3,0.3").is_err(), "past the right edge");
        assert!(Rect::parse("0,0,0.01,0.5").is_err(), "too small");
        assert!(Rect::parse("1,2,3").is_err());
        assert!(Rect::parse("a,b,c,d").is_err());
    }

    #[test]
    fn filter_graphs_end_in_v() {
        let cam = Rect { x: 0.75, y: 0.0, w: 0.25, h: 0.3 };
        let game = Rect { x: 0.1, y: 0.0, w: 0.8, h: 1.0 };
        for l in [Layout::Wide, Layout::Blur, Layout::Crop { x: 0.5 }, Layout::Split { facecam: cam, gameplay: game, top: 0.4 }] {
            let f = l.filter(Some("captions.ass"));
            assert!(f.starts_with("[0:v]") && f.ends_with("ass='captions.ass'[v]"), "{f}");
            assert!(l.filter(None).ends_with("[base]null[v]"));
        }
        let split = Layout::Split { facecam: cam, gameplay: game, top: 0.4 }.filter(None);
        assert!(split.contains("crop=1080:768") && split.contains("crop=1080:1152") && split.contains("vstack"), "{split}");
        assert_eq!(escape_filter_path("C:/a b/it's.ass"), "'C:/a b/it'\\''s.ass'");
    }

    #[test]
    fn arguments_write_a_temporary_mp4() {
        let job = RenderJob {
            dir: PathBuf::from("."),
            input: "clip.ts".into(),
            captions: None,
            output: "short.mp4".into(),
            layout: Layout::Blur,
            encoding: Encoding::default(),
            duration: 30.0,
        };
        let a = job.args();
        assert_eq!(a.last().unwrap(), "short.mp4.tmp");
        let i = a.iter().position(|x| x == "-i").unwrap();
        assert_eq!(a[i + 1], "clip.ts");
        assert!(a.windows(2).any(|w| w[0] == "-crf" && w[1] == "20"));
        assert!(a.windows(2).any(|w| w[0] == "-map" && w[1] == "0:a:0?"), "clips without audio still render");
    }
}
