//! `kickcapture render`: clips -> MP4s with burned-in captions, 9:16 for
//! Shorts (`short.mp4`) and/or 16:9 (`wide.mp4`), with FFmpeg.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use kickcapture_clips::{
    CLIP_FILE, CLIP_INFO, ClipInfo,
    clips::list_clips,
    review::{Decision, Review},
    transcript::ClipTranscript,
};
use kickcapture_core::{
    config::{ChannelRender, RenderSettings, Settings},
    storage::MANIFEST_FILE,
};
use kickcapture_render::{
    Encoding, Error as RenderError, Ffmpeg, Layout, Rect, RenderJob,
    captions::{CaptionStyle, Color, Line, Word, build_ass},
    render,
};
use tokio_util::sync::CancellationToken;

use crate::{
    args::RenderArgs,
    commands::{exit, install_ctrl_c},
    logging,
};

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
                bail!("{} has no clips yet; make them with `kickcapture clips {}`", p.display(), p.display());
            }
            let before = out.len();
            for (dir, _) in clips {
                let d = Review::load(&dir).map(|r| r.decision).unwrap_or_default();
                if (approved && d == Decision::Keep) || (!approved && d != Decision::Discard) {
                    out.push(dir);
                }
            }
            if approved && out.len() == before {
                bail!("no clip of {} is marked keep yet; review them with `kickcapture review {}`", p.display(), p.display());
            }
        } else {
            bail!("{} is neither a clip (clips/NN) nor a recording directory", p.display());
        }
    }
    Ok(out)
}

/// The 9:16 layout for a clip of `channel`.
pub fn layout_for(cfg: &RenderSettings, channel: &str, args: &RenderArgs) -> Result<Layout> {
    let ch: ChannelRender = cfg.channels.get(&channel.to_lowercase()).cloned().unwrap_or_default();
    let name = args.layout.clone().or(ch.layout.clone()).unwrap_or_else(|| cfg.layout.clone());
    Ok(match name.as_str() {
        "blur" => Layout::Blur,
        "crop" => Layout::Crop { x: ch.crop_x.unwrap_or(0.5) },
        "split" => {
            let cam = args.facecam.clone().or(ch.facecam.clone()).with_context(|| {
                format!("the split layout needs the facecam position: --facecam x,y,w,h or [render.channels.{channel}] facecam")
            })?;
            let game = args.gameplay.clone().or(ch.gameplay.clone()).unwrap_or_else(|| "0.1,0,0.8,1".into());
            Layout::Split { facecam: Rect::parse(&cam)?, gameplay: Rect::parse(&game)?, top: ch.facecam_height.unwrap_or(0.4) }
        }
        other => bail!("unknown layout `{other}` (blur, crop, split)"),
    })
}

fn style_for(cfg: &RenderSettings, layout: &Layout) -> CaptionStyle {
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

pub async fn render_cmd(settings: Settings, args: RenderArgs) -> Result<ExitCode> {
    let cfg = &settings.render;
    let format = args.format.clone().unwrap_or_else(|| cfg.format.clone());
    let formats: Vec<bool> = match format.as_str() {
        "short" => vec![true],
        "wide" => vec![false],
        "both" => vec![true, false],
        other => bail!("--format must be short, wide or both (not `{other}`)"),
    };
    let clips = select_clips(&args.paths, args.approved)?;
    let ffmpeg = Ffmpeg::locate(cfg.ffmpeg.as_deref()).await?;
    tracing::debug!(ffmpeg = %ffmpeg.version, "using FFmpeg");
    let encoding = Encoding {
        crf: args.crf.unwrap_or(cfg.crf).min(51),
        preset: args.preset.clone().unwrap_or_else(|| cfg.preset.clone()),
        ..Encoding::default()
    };
    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());
    let (mut made, mut skipped, mut failed) = (0, 0, 0);
    for clip in &clips {
        let info = ClipInfo::load(clip)?;
        let name = format!("clips/{:02}", info.index);
        let transcript = ClipTranscript::load(clip).ok().flatten().filter(|t| t.timestamps);
        let captions = cfg.captions && !args.no_captions;
        if captions && transcript.is_none() {
            eprintln!(" {name}: no timed transcript, so no captions (kickcapture transcribe {})", clip.display());
        }
        for &vertical in &formats {
            let layout = if vertical { layout_for(cfg, &info.channel, &args)? } else { Layout::Wide };
            let (out, ass_name) = if vertical { (SHORT_FILE, "captions.ass") } else { (WIDE_FILE, "captions-wide.ass") };
            if !args.force && up_to_date(clip, &clip.join(out)) {
                eprintln!(" {name}: {out} is up to date (--force to render again)");
                skipped += 1;
                continue;
            }
            let ass = match (&transcript, captions) {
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
                dir: clip.clone(),
                input: CLIP_FILE.into(),
                captions: ass,
                output: out.into(),
                layout: layout.clone(),
                encoding: encoding.clone(),
                duration: info.duration,
            };
            match render_with_progress(&ffmpeg, &job, &format!("{name} {out}"), &cancel).await {
                Ok(()) => {
                    made += 1;
                    record(clip, out, &layout, job.captions.is_some());
                    eprintln!(" {name}: {} ({})", clip.join(out).display(), describe(&layout));
                }
                Err(RenderError::Cancelled) => {
                    eprintln!(" Stopped.");
                    return Ok(ExitCode::from(exit::INTERRUPTED_BY_USER));
                }
                Err(e) => {
                    eprintln!(" {name}: {out} failed: {e}");
                    failed += 1;
                }
            }
        }
    }
    eprintln!(
        "\n Rendered {made} file(s){}{}.",
        if skipped > 0 { format!(", {skipped} up to date") } else { String::new() },
        if failed > 0 { format!(", {failed} FAILED") } else { String::new() }
    );
    if made + skipped > 0 && failed == 0 {
        eprintln!(" Next: kickcapture publish {} --approved   (uploads short.mp4 as a Short)", args.paths[0].display());
    }
    Ok(ExitCode::from(if failed == 0 { exit::OK } else { exit::ERROR }))
}

fn describe(layout: &Layout) -> &'static str {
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
    let mut v: serde_json::Value = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| serde_json::json!({}));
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

async fn render_with_progress(ffmpeg: &Ffmpeg, job: &RenderJob, label: &str, cancel: &CancellationToken) -> Result<(), RenderError> {
    let multi = MultiProgress::with_draw_target(ProgressDrawTarget::stderr_with_hz(4));
    let bar = multi.add(ProgressBar::new(1000));
    bar.set_style(
        ProgressStyle::with_template(" {prefix} [{bar:30}] {percent}% ETA {eta}")
            .unwrap_or_else(|_| ProgressStyle::default_bar())
            .progress_chars("=> "),
    );
    bar.set_prefix(label.to_owned());
    bar.enable_steady_tick(Duration::from_millis(250));
    logging::set_active(Some(multi.clone()));
    let r = render(ffmpeg, job, &|p| bar.set_position((p * 1000.0) as u64), cancel).await;
    bar.finish_and_clear();
    logging::set_active(None);
    r
}
