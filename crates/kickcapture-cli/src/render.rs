//! `kickcapture render`: clips -> MP4s with burned-in captions, 9:16 for
//! Shorts (`short.mp4`) and/or 16:9 (`wide.mp4`), with FFmpeg.

use std::process::ExitCode;

use anyhow::Result;
use kickcapture_core::config::Settings;
use kickcapture_pipeline::{
    Reporter, is_cancelled,
    render::{LayoutOverrides, RenderRequest, Rendered, describe, formats, render_clip, select_clips},
};
use kickcapture_render::Ffmpeg;
use tokio_util::sync::CancellationToken;

use crate::{
    args::RenderArgs,
    commands::{exit, install_ctrl_c},
    progress::CliReporter,
};

pub async fn render_cmd(settings: Settings, args: RenderArgs) -> Result<ExitCode> {
    let cfg = &settings.render;
    let mut req = RenderRequest::from_settings(cfg)?;
    if let Some(f) = &args.format {
        req.formats = formats(f)?;
    }
    req.layout = LayoutOverrides { layout: args.layout.clone(), facecam: args.facecam.clone(), gameplay: args.gameplay.clone() };
    req.captions = cfg.captions && !args.no_captions;
    req.force = args.force;
    if let Some(c) = args.crf {
        req.encoding.crf = c.min(51);
    }
    if let Some(p) = &args.preset {
        req.encoding.preset.clone_from(p);
    }
    let clips = select_clips(&args.paths, args.approved)?;
    let ffmpeg = Ffmpeg::locate(cfg.ffmpeg.as_deref()).await?;
    tracing::debug!(ffmpeg = %ffmpeg.version, "using FFmpeg");
    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());
    let reporter = CliReporter::new();
    let (mut made, mut skipped, mut failed) = (0, 0, 0);
    for clip in &clips {
        let name = clip.file_name().map(|n| format!("clips/{}", n.to_string_lossy())).unwrap_or_default();
        match render_clip(cfg, &ffmpeg, clip, &req, &reporter, &cancel).await {
            Ok(outs) => {
                for o in outs {
                    match o {
                        Rendered::Made { file, layout, .. } => {
                            made += 1;
                            eprintln!(" {name}: {} ({})", clip.join(file).display(), describe(&layout));
                        }
                        Rendered::UpToDate { file } => {
                            skipped += 1;
                            eprintln!(" {name}: {file} is up to date (--force to render again)");
                        }
                    }
                }
            }
            Err(e) if is_cancelled(&e) => {
                reporter.step_done();
                eprintln!(" Stopped.");
                return Ok(ExitCode::from(exit::INTERRUPTED_BY_USER));
            }
            Err(e) => {
                reporter.step_done();
                eprintln!(" {name}: failed: {e:#}");
                failed += 1;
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
