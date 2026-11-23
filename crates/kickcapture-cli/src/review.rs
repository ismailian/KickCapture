//! `kickcapture review <recording>`: the review page in your browser.

use std::process::ExitCode;

use anyhow::Result;
use kickcapture_core::config::Settings;
use kickcapture_render::Ffmpeg;
use kickcapture_review::ReviewServer;
use tokio_util::sync::CancellationToken;

use crate::{args::ReviewArgs, commands::exit, youtube::open_browser};

pub async fn review_cmd(settings: Settings, args: ReviewArgs) -> Result<ExitCode> {
    let ffmpeg = Ffmpeg::locate(settings.render.ffmpeg.as_deref()).await.ok();
    if ffmpeg.is_none() {
        eprintln!(" Note: FFmpeg not found, so only rendered clips (kickcapture render) can be played on the page.");
    }
    let stop = CancellationToken::new();
    let server = ReviewServer::start(&args.dir, args.port.unwrap_or(0), ffmpeg, stop.clone()).await?;
    eprintln!(" Review page: {}", server.url);
    if !args.no_browser && !open_browser(&server.url) {
        eprintln!(" (could not start a browser; open the address above)");
    }
    eprintln!(" Keep or discard each clip there; decisions are saved as you go. Press Ctrl+C when done.");
    let s = stop.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        s.cancel();
    });
    server.wait().await;
    eprintln!("\n Next: kickcapture render {d} --approved, then kickcapture publish {d} --approved", d = args.dir.display());
    Ok(ExitCode::from(exit::OK))
}
