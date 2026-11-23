//! The app: five panels like a control center.
//!
//! ```text
//! +--------------------------------------------------------------+
//! | KICKCAPTURE / CONTROL CENTER        clock · status pills      |
//! +-----------+----------------------------------+---------------+
//! | CHANNELS  |  RECORDINGS | STUDIO | SETTINGS  |  LIBRARY      |
//! | add, list |  3 x 2 grid of recordings        |  recordings,  |
//! | WATCHING  |  (or the clip studio / settings) |  PIPELINE     |
//! |           +----------------------------------+               |
//! |           |  FEED · LOGS · JOBS              |               |
//! +-----------+----------------------------------+---------------+
//! ```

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Grid,
    Studio,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BottomTab {
    Feed,
    Logs,
    Jobs,
}

/// Preferences of the app itself (not shared with the command line).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub previews: bool,
    pub bottom_tab_logs: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { previews: true, bottom_tab_logs: false }
    }
}

const PREFS_KEY: &str = "prefs";

pub struct App {
    pub engine: Arc<Engine>,
    pub logs: LogBuffer,
    placement: Placement,
    pub prefs: Prefs,
    pub page: Page,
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
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, logs: LogBuffer) -> Result<Self> {
        theme::install_fonts(&cc.egui_ctx, &crate::assets::fonts_dir());
        theme::install_style(&cc.egui_ctx);
        let saved_pos = cc.storage.and_then(|s| eframe::get_value::<egui::Pos2>(s, POS_KEY));
        let prefs: Prefs = cc.storage.and_then(|s| eframe::get_value(s, PREFS_KEY)).unwrap_or_default();
        let engine = Engine::start(cc.egui_ctx.clone())?;
        tracing::info!(version = env!("CARGO_PKG_VERSION"), config = %engine.config_path.display(), "KickCapture started");
        Ok(Self {
            engine,
            logs,
            placement: Placement { saved_pos, ..Placement::default() },
            prefs,
            page: Page::Grid,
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
        })
    }

    /// The audio output, opened on first use.
    pub fn audio(&mut self) -> Option<&AudioOut> {
        self.audio.get_or_insert_with(AudioOut::open).as_ref()
    }

    pub fn notify(&mut self, msg: impl Into<String>, error: bool) {
        self.toast = Some((msg.into(), error, std::time::Instant::now()));
    }

    /// Shows a recording in the library and the studio.
    pub fn open_studio(&mut self, dir: PathBuf) {
        self.library.selected = Some(dir.clone());
        self.studio.open(dir);
        self.page = Page::Studio;
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.placement.update(&ctx);

        egui::Panel::top("topbar")
            .exact_size(px(52.0))
            .frame(egui::Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(16, 0)).stroke(Stroke::new(1.0, theme::LINE)))
            .show(ui, |ui| ui::topbar::show(self, ui));

        egui::Panel::left("channels")
            .resizable(true)
            .default_size(px(300.0))
            .size_range(px(240.0)..=px(420.0))
            .frame(theme::side_frame())
            .show(ui, |ui| ui::channels::show(self, ui));

        egui::Panel::right("library")
            .resizable(true)
            .default_size(px(330.0))
            .size_range(px(270.0)..=px(480.0))
            .frame(theme::side_frame())
            .show(ui, |ui| ui::library::show(self, ui));

        egui::Panel::bottom("bottom")
            .resizable(true)
            .default_size(px(260.0))
            .size_range(px(120.0)..=px(560.0))
            .frame(egui::Frame::new().fill(theme::FEED).inner_margin(Margin::symmetric(16, 8)).stroke(Stroke::new(1.0, theme::LINE)))
            .show(ui, |ui| {
                // The chat pane shares the bottom panel, on the right.
                egui::Panel::right("chat-pane")
                    .resizable(true)
                    .default_size(px(460.0))
                    .size_range(px(280.0)..=px(900.0))
                    .frame(egui::Frame::new().fill(theme::FEED).inner_margin(Margin { left: 12, right: 0, top: 0, bottom: 0 }).stroke(Stroke::new(1.0, theme::LINE)))
                    .show(ui, |ui| ui::chat::show(self, ui));
                ui::bottom::show(self, ui);
            });

        egui::CentralPanel::no_frame().show(ui, |ui| {
            let rect = ui.max_rect();
            theme::paint_stage_grid(ui.painter(), rect);
            egui::Frame::new().inner_margin(Margin::symmetric(16, 12)).show(ui, |ui| {
                ui::center_header(self, ui);
                ui.add_space(px(8.0));
                match self.page {
                    Page::Grid => ui::grid::show(self, ui),
                    Page::Studio => ui::studio::show(self, ui),
                    Page::Settings => ui::settings::show(self, ui),
                }
            });
        });

        ui::dialogs::show(self, &ctx);
        self.show_toast(&ctx);

        // Calm repaint: clocks and counters tick once a second; previews,
        // the player and jobs ask for more themselves.
        ctx.request_repaint_after(Duration::from_millis(if self.engine.active_slots() > 0 { 500 } else { 1000 }));
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if let Some(p) = self.placement.last_pos {
            eframe::set_value(storage, POS_KEY, &p);
        }
        eframe::set_value(storage, PREFS_KEY, &self.prefs);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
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
        if at.elapsed() > Duration::from_secs(5) {
            self.toast = None;
            return;
        }
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -24.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let color = if error { theme::RED } else { theme::CYAN };
                egui::Frame::new()
                    .fill(theme::ELEV)
                    .stroke(Stroke::new(1.0, color.gamma_multiply(0.7)))
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.label(RichText::new(&msg).font(theme::font(13.0, Weight::Medium)).color(if error { theme::RED_TEXT } else { theme::TEXT }));
                    });
            });
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}
