//! The app window, laid out like SecureWire:
//!
//! ```text
//! +--------------------------------------------------------------------------+
//! | CHANNELS    | [Recordings] [Studio]   (folder) (gear)     | LIBRARY       |
//! | > Live      |   3 x 2 grid of recordings                  | > Recordings  |
//! | > Offline   |   (or the clip studio)                      | > Recording   |
//! | > Watching  +----------------------------------+----------+ > Pipeline    |
//! |             | FEED  LOGS (Studio: JOBS table)  | CHAT     |               |
//! +-------------+----------------------------------+----------+---------------+
//! | status bar: recording · watching · jobs · OpenAI · YouTube · UTC          |
//! +--------------------------------------------------------------------------+
//! ```
//!
//! The studio is the same `App` in [`Mode::Studio`], in its own window
//! (`kickcapture-studio`): see [`ui::studio`].

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::Result;
use eframe::egui::{self, Margin, RichText, Stroke};

use crate::{
    engine::{Engine, player::AudioOut},
    logs::LogBuffer,
    theme::{self, Weight, px},
    ui,
    window::{POS_KEY, Placement},
};

/// Which of the two apps this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `kickcapture-app`: channels, recordings, watches, chat, clip jobs.
    Capture,
    /// `kickcapture-studio`: review, title, render and publish clips.
    Studio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BottomTab {
    Feed,
    Logs,
}

/// Preferences of the app itself (not shared with the command line).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub previews: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { previews: true }
    }
}

const PREFS_KEY: &str = "prefs";

pub struct App {
    pub mode: Mode,
    pub engine: Arc<Engine>,
    pub logs: LogBuffer,
    placement: Placement,
    pub prefs: Prefs,
    pub bottom: BottomTab,
    pub bottom_ui: ui::bottom::BottomUi,
    pub chat: ui::chat::ChatUi,
    pub channels: ui::channels::ChannelsUi,
    pub grid: ui::grid::GridUi,
    pub library: ui::library::LibraryUi,
    pub studio: ui::studio::StudioUi,
    pub settings: ui::settings::SettingsUi,
    pub dialogs: ui::dialogs::Dialogs,
    pub audio: Option<Option<AudioOut>>,
    pub toast: Option<(String, bool, std::time::Instant)>,
    inbox: crate::handoff::Inbox,
    synced: std::time::Instant,
    /// Studio: closing was asked while jobs run (confirm first).
    pub confirm_close: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, logs: LogBuffer, mode: Mode) -> Result<Self> {
        theme::install_fonts(&cc.egui_ctx, &crate::assets::fonts_dir());
        theme::install_style(&cc.egui_ctx);
        let saved_pos = cc.storage.and_then(|s| eframe::get_value::<egui::Pos2>(s, POS_KEY));
        let prefs: Prefs = cc.storage.and_then(|s| eframe::get_value(s, PREFS_KEY)).unwrap_or_default();
        let engine = Engine::start(cc.egui_ctx.clone(), mode == Mode::Capture)?;
        tracing::info!(version = env!("CARGO_PKG_VERSION"), ?mode, config = %engine.config_path.display(), "KickCapture started");
        Ok(Self {
            mode,
            engine,
            logs,
            placement: Placement { saved_pos, ..Placement::default() },
            prefs,
            bottom: BottomTab::Feed,
            bottom_ui: Default::default(),
            chat: Default::default(),
            channels: Default::default(),
            grid: Default::default(),
            library: Default::default(),
            studio: Default::default(),
            settings: Default::default(),
            dialogs: Default::default(),
            audio: None,
            toast: None,
            inbox: Default::default(),
            synced: std::time::Instant::now(),
            confirm_close: false,
        })
    }

    pub fn notify(&mut self, msg: impl Into<String>, error: bool) {
        self.toast = Some((msg.into(), error, std::time::Instant::now()));
    }

    /// Shows a recording in the studio app (started if it isn't running).
    pub fn open_studio(&mut self, dir: PathBuf) {
        self.library.selected = Some(dir.clone());
        match crate::handoff::open_in_studio(&self.engine.config_path, &dir) {
            Ok(()) => self.notify("Opening in the Studio…", false),
            Err(e) => {
                tracing::error!(error = %e, "cannot open the studio");
                self.notify(format!("Cannot open the Studio: {e}"), true);
            }
        }
    }

    /// Every few seconds: settings and sign-in the other app changed.
    fn sync(&mut self, ctx: &egui::Context) {
        if self.mode == Mode::Studio
            && let Some(dir) = self.inbox.poll(&self.engine.config_path)
        {
            if !dir.as_os_str().is_empty() {
                self.engine.refresh_entry(&dir);
                self.studio.open(dir);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if self.synced.elapsed() >= Duration::from_secs(3) {
            self.synced = std::time::Instant::now();
            self.engine.sync_from_disk();
        }
    }

    pub fn open_settings(&mut self) {
        self.settings.open(&self.engine);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.placement.update(&ctx);
        self.sync(&ctx);
        if self.mode == Mode::Studio {
            ui::studio::window(self, ui);
            ui::dialogs::show(self, &ctx);
            ui::settings::show_dialog(self, &ctx);
            self.show_toast(&ctx);
            ctx.request_repaint_after(Duration::from_millis(1000));
            return;
        }

        egui::Panel::bottom("statusbar")
            .exact_size(px(28.0))
            .frame(theme::pane_frame(theme::BAR))
            .show(ui, |ui| ui::statusbar::show(self, ui));

        egui::Panel::left("channels")
            .resizable(true)
            .default_size(px(330.0))
            .size_range(px(260.0)..=px(460.0))
            .frame(theme::pane_frame(theme::PANEL))
            .show(ui, |ui| ui::channels::show(self, ui));

        egui::Panel::right("library")
            .resizable(true)
            .default_size(px(400.0))
            .size_range(px(300.0)..=px(560.0))
            .frame(theme::pane_frame(theme::PANEL_2))
            .show(ui, |ui| ui::library::show(self, ui));

        egui::Panel::bottom("bottom-pane")
            .resizable(true)
            .default_size(px(250.0))
            .size_range(px(150.0)..=px(620.0))
            .frame(theme::pane_frame(theme::PANEL))
            .show(ui, |ui| {
                // The chat pane shares the bottom area, on the right.
                egui::Panel::right("chat-pane")
                    .resizable(true)
                    .default_size(px(520.0))
                    .size_range(px(300.0)..=px(1000.0))
                    .frame(theme::pane_frame(theme::PANEL))
                    .show(ui, |ui| ui::chat::show(self, ui));
                ui::bottom::show(self, ui);
            });

        egui::CentralPanel::no_frame().show(ui, |ui| {
            let rect = ui.max_rect();
            theme::paint_stage(ui.painter(), rect);
            ui::center_header(self, ui);
            egui::Frame::new().inner_margin(Margin::same(px(12.0) as i8)).show(ui, |ui| ui::grid::show(self, ui));
        });

        ui::dialogs::show(self, &ctx);
        ui::settings::show_dialog(self, &ctx);
        self.show_toast(&ctx);

        // Calm repaint: clocks and counters tick once a second; previews,
        // the player, chat and jobs ask for more themselves.
        ctx.request_repaint_after(Duration::from_millis(if self.engine.active_slots() > 0 { 500 } else { 1000 }));
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if let Some(p) = self.placement.last_pos {
            eframe::set_value(storage, POS_KEY, &p);
        }
        eframe::set_value(storage, PREFS_KEY, &self.prefs);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.mode == Mode::Studio {
            crate::handoff::Inbox::close(&self.engine.config_path);
        }
        // Recordings finish their in-flight segments; everything is
        // journaled, so an interrupted recording can be recovered later.
        self.engine.stop_all();
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        while self.engine.active_slots() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl App {
    fn show_toast(&mut self, ctx: &egui::Context) {
        let Some((msg, error, at)) = self.toast.clone() else { return };
        if at.elapsed() > Duration::from_secs(4) {
            self.toast = None;
            return;
        }
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -px(44.0)))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let color = if error { theme::RED } else { theme::CYAN };
                egui::Frame::new()
                    .fill(theme::ELEV)
                    .stroke(Stroke::new(1.0, color.gamma_multiply(0.7)))
                    .corner_radius(6)
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.label(RichText::new(&msg).font(theme::font(13.5, Weight::Medium)).color(if error { theme::RED_TEXT } else { theme::TEXT }));
                    });
            });
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}
