//! Rendering clips: which clips, which layout, captions, FFmpeg runs.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kickcapture_clips::{
    CLIP_FILE, CLIP_INFO, ClipInfo,
    clips::list_clips,
    review::{Decision, Review},
    transcript::ClipTranscript,
};
use kickcapture_core::{
    config::{ChannelRender, RenderSettings},
    storage::MANIFEST_FILE,
};
use kickcapture_render::{
    Encoding, Ffmpeg, Layout, Rect, RenderJob,
    captions::{CaptionStyle, Color, Line, Word, build_ass},
    render,
};
use tokio_util::sync::CancellationToken;

use crate::Reporter;

pub const SHORT_FILE: &str = "short.mp4";
pub const WIDE_FILE: &str = "wide.mp4";
pub const RENDER_INFO: &str = "render.json";

/// Clip directories from paths: a clip as given, or a recording's clips:
/// the ones you kept (`approved`), or all but the discarded ones.
pub fn select_clips(paths: &[PathBuf], approved: bool) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in paths {
        if p.join(CLIP_INFO).is_file() {
            out.push(p.clone());
        } else if p.join(MANIFEST_FILE).is_file() {
            let clips = list_clips(p)?;
            if clips.is_empty() {
                bail!("{} has no clips yet; make them first", p.display());
            }
            let before = out.len();
            for (dir, _) in clips {
                let d = Review::load(&dir).map(|r| r.decision).unwrap_or_default();
                if (approved && d == Decision::Keep) || (!approved && d != Decision::Discard) {
                    out.push(dir);
                }
            }
            if approved && out.len() == before {
                bail!("no clip of {} is marked keep yet; review them first", p.display());
            }
        } else {
            bail!("{} is neither a clip (clips/NN) nor a recording directory", p.display());
        }
    }
    Ok(out)
}

/// Layout choices that override the configuration.
#[derive(Debug, Clone, Default)]
pub struct LayoutOverrides {
    pub layout: Option<String>,
    pub facecam: Option<String>,
    pub gameplay: Option<String>,
}

/// The 9:16 layout for a clip of `channel`.
pub fn layout_for(cfg: &RenderSettings, channel: &str, o: &LayoutOverrides) -> Result<Layout> {
    let ch: ChannelRender = cfg.channels.get(&channel.to_lowercase()).cloned().unwrap_or_default();
    let name = o.layout.clone().or(ch.layout.clone()).unwrap_or_else(|| cfg.layout.clone());
    Ok(match name.as_str() {
        "blur" => Layout::Blur,
        "crop" => Layout::Crop { x: ch.crop_x.unwrap_or(0.5) },
        "split" => {
            let cam = o.facecam.clone().or(ch.facecam.clone()).with_context(|| {
                format!("the split layout needs the facecam position (x,y,w,h), e.g. in [render.channels.{channel}]")
            })?;
            let game = o.gameplay.clone().or(ch.gameplay.clone()).unwrap_or_else(|| "0.1,0,0.8,1".into());
            Layout::Split { facecam: Rect::parse(&cam)?, gameplay: Rect::parse(&game)?, top: ch.facecam_height.unwrap_or(0.4) }
        }
        other => bail!("unknown layout `{other}` (blur, crop, split)"),
    })
}

/// Caption style for a layout, from the configuration.
pub fn style_for(cfg: &RenderSettings, layout: &Layout) -> CaptionStyle {
    let color = |s: &str, d: Color| Color::parse(s).unwrap_or(d);
    let vertical = layout.is_vertical();
    let auto = if vertical { 88 } else { 64 };
    CaptionStyle {
        font: cfg.caption_font.clone(),
        size: if cfg.caption_size > 0 { cfg.caption_size } else { auto },
        text: color(&cfg.text_color, Color(255, 255, 255)),
        highlight: color(&cfg.highlight_color, Color(255, 212, 0)),
        outline: color(&cfg.outline_color, Color(0, 0, 0)),
        outline_px: if vertical { 7.0 } else { 5.0 },
        uppercase: cfg.uppercase,
        max_words: cfg.words_per_caption,
        max_chars: if vertical { 18 } else { 32 },
        margin_v: layout.caption_margin(),
        play_res: layout.size(),
    }
}

/// Whether `out` is newer than the clip it was made from.
pub fn up_to_date(clip: &Path, out: &Path) -> bool {
    let m = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    matches!((m(&clip.join(CLIP_FILE)), m(out)), (Some(c), Some(o)) if o >= c)
}

/// `short`, `wide` or `both` as vertical flags.
pub fn formats(format: &str) -> Result<Vec<bool>> {
    Ok(match format {
        "short" => vec![true],
        "wide" => vec![false],
        "both" => vec![true, false],
        other => bail!("the format must be short, wide or both (not `{other}`)"),
    })
}

/// What to render.
#[derive(Debug, Clone)]
pub struct RenderRequest {
    /// `true` = 9:16 short.mp4, `false` = 16:9 wide.mp4.
    pub formats: Vec<bool>,
    pub layout: LayoutOverrides,
    pub captions: bool,
    pub force: bool,
    pub encoding: Encoding,
}

impl RenderRequest {
    pub fn from_settings(cfg: &RenderSettings) -> Result<Self> {
        Ok(Self {
            formats: formats(&cfg.format)?,
            layout: LayoutOverrides::default(),
            captions: cfg.captions,
            force: false,
            encoding: Encoding { crf: cfg.crf.min(51), preset: cfg.preset.clone(), ..Encoding::default() },
        })
    }
}

/// One output of [`render_clip`].
#[derive(Debug, Clone)]
pub enum Rendered {
    Made { file: String, layout: Layout, captions: bool },
    UpToDate { file: String },
}

/// Renders one clip in the requested formats. `reporter` gets the
/// progress of each file as a percentage.
pub async fn render_clip(
    cfg: &RenderSettings,
    ffmpeg: &Ffmpeg,
    clip: &Path,
    req: &RenderRequest,
    reporter: &dyn Reporter,
    cancel: &CancellationToken,
) -> Result<Vec<Rendered>> {
    let info = ClipInfo::load(clip)?;
    let name = format!("clips/{:02}", info.index);
    let transcript = ClipTranscript::load(clip).ok().flatten().filter(|t| t.timestamps);
    if req.captions && transcript.is_none() {
        reporter.info(&format!("{name}: no timed transcript, so no captions"));
    }
    let mut out = Vec::new();
    for &vertical in &req.formats {
        let layout = if vertical { layout_for(cfg, &info.channel, &req.layout)? } else { Layout::Wide };
        let (file, ass_name) = if vertical { (SHORT_FILE, "captions.ass") } else { (WIDE_FILE, "captions-wide.ass") };
        if !req.force && up_to_date(clip, &clip.join(file)) {
            out.push(Rendered::UpToDate { file: file.into() });
            continue;
        }
        let ass = match (&transcript, req.captions) {
            (Some(t), true) => {
                let words: Vec<Word> = t.words.iter().map(|w| Word { start: w.start, end: w.end, text: w.word.clone() }).collect();
                let lines: Vec<Line> = t.phrases.iter().map(|p| Line { start: p.start, end: p.end, text: p.text.clone() }).collect();
                let hook = info
                    .ai
                    .as_ref()
                    .map(|a| a.hook.trim())
                    .filter(|h| !h.is_empty() && cfg.hook_seconds > 0.0 && vertical)
                    .map(|h| (h, cfg.hook_seconds));
                let text = build_ass(&words, &lines, info.duration, &style_for(cfg, &layout), hook);
                kickcapture_core::util::write_atomic(&clip.join(ass_name), text.as_bytes())?;
                Some(ass_name.to_owned())
            }
            _ => None,
        };
        let job = RenderJob {
            dir: clip.to_path_buf(),
            input: CLIP_FILE.into(),
            captions: ass,
            output: file.into(),
            layout: layout.clone(),
            encoding: req.encoding.clone(),
            duration: info.duration,
        };
        let stage = format!("{name} {file}");
        render(ffmpeg, &job, &|p| reporter.progress(&stage, (p * 1000.0) as u64, 1000, "‰"), cancel).await?;
        reporter.step_done();
        record(clip, file, &layout, job.captions.is_some());
        out.push(Rendered::Made { file: file.into(), layout, captions: job.captions.is_some() });
    }
    Ok(out)
}

pub fn describe(layout: &Layout) -> &'static str {
    match layout {
        Layout::Wide => "16:9",
        Layout::Blur => "9:16, blurred background",
        Layout::Crop { .. } => "9:16, cropped",
        Layout::Split { .. } => "9:16, facecam over gameplay",
    }
}

/// `render.json`: what each rendered file is.
fn record(clip: &Path, file: &str, layout: &Layout, captions: bool) {
    let path = clip.join(RENDER_INFO);
    let mut v: serde_json::Value =
        std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| serde_json::json!({}));
    if !v.is_object() {
        v = serde_json::json!({});
    }
    v[file] = serde_json::json!({
        "layout": describe(layout),
        "vertical": layout.is_vertical(),
        "captions": captions,
        "rendered_at": chrono::Utc::now(),
    });
    if let Ok(b) = serde_json::to_vec_pretty(&v) {
        let _ = kickcapture_core::util::write_atomic(&path, &b);
    }
}
