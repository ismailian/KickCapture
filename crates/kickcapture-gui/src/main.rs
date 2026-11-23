//! KickCapture desktop app: record, watch, clip and publish Kick
//! livestreams. Uses the same libraries as the command line tool, which it
//! never runs or depends on.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![deny(unsafe_code)]

mod app;
mod assets;
mod engine;
mod logs;
mod theme;
mod ui;
mod window;

use std::sync::{Arc, Mutex};

use eframe::egui;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

fn main() -> eframe::Result<()> {
    let logs = logs::LogBuffer::default();
    let repaint: Arc<Mutex<Option<egui::Context>>> = Arc::default();
    init_logging(&logs, &repaint);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("KickCapture")
        .with_app_id("kickcapture")
        .with_visible(false) // shown once sized and placed (first frame)
        .with_maximized(false)
        .with_minimize_button(true)
        .with_min_inner_size([1100.0, 680.0]);
    if let Some(icon) = assets::icon_png().and_then(|b| eframe::icon_data::from_png_bytes(&b).ok()) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        // Only the position is remembered (by the app), never a size or a
        // maximized state.
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(
        "KickCapture",
        options,
        Box::new(move |cc| {
            *repaint.lock().unwrap_or_else(|e| e.into_inner()) = Some(cc.egui_ctx.clone());
            Ok(Box::new(app::App::new(cc, logs)?))
        }),
    )
}

/// Logs to the LOGS tab and to `kickcapture-app.log` next to the configuration.
fn init_logging(buffer: &logs::LogBuffer, repaint: &Arc<Mutex<Option<egui::Context>>>) {
    let filter = EnvFilter::try_from_env("KICKCAPTURE_LOG").unwrap_or_else(|_| EnvFilter::new("info,eframe=warn,egui=warn,wgpu=warn,naga=warn"));
    let layer = logs::BufferLayer { buffer: buffer.clone(), repaint: Arc::clone(repaint) };
    let file = kickcapture_core::config::Settings::default_path()
        .and_then(|p| p.parent().map(|d| d.join("kickcapture-app.log")))
        .and_then(|p| {
            let _ = std::fs::create_dir_all(p.parent()?);
            std::fs::OpenOptions::new().create(true).append(true).open(p).ok()
        });
    let file_layer = file.map(|f| tracing_subscriber::fmt::layer().with_ansi(false).with_writer(Mutex::new(f)));
    let _ = tracing_subscriber::registry().with(filter).with(layer).with(file_layer).try_init();
}
