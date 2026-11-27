//! The panes.

pub mod bottom;
pub mod channels;
pub mod chat;
pub mod dialogs;
pub mod grid;
pub mod library;
pub mod settings;
pub mod statusbar;
pub mod studio;

use eframe::egui::{self, Align, Layout, Ui};

use crate::{
    app::App,
    engine::MAX_SLOTS,
    theme::{self, Icon, px},
};

/// The stream area's header, which is also the app's only header: the page
/// tabs, what the page shows, and the actions on the right (previews,
/// recordings folder, settings).
pub fn center_header(app: &mut App, ui: &mut Ui) {
    // Same height and hairline as the side panes' headers, so the three
    // header lines run as one.
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), theme::header_h()), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, theme::TAB_BG);
    theme::header_line(ui.painter(), rect);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(px(4.0), 0.0))).layout(Layout::left_to_right(Align::Center)));
    let ui = &mut child;
    let active = app.engine.active_slots();
    let rec_badge = (active > 0).then(|| (format!("{active}/{MAX_SLOTS}"), theme::RED_TEXT));
    let items = [
        theme::Tab { icon: Some(Icon::Grid), label: "Recordings", badge: rec_badge },
    ];
    theme::tabs(ui, &items, 0);
    ui.add_space(px(12.0));
    let (r, _) = ui.allocate_exact_size(egui::vec2(px(10.0), px(10.0)), egui::Sense::hover());
    theme::dot(ui.painter(), r.center(), if active > 0 { theme::RED } else { theme::DIM }, 4.0);
    ui.label(theme::m(format!("{active}/{MAX_SLOTS} recording"), 12.5, if active > 0 { theme::TEXT_2 } else { theme::MUTED }));
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.add_space(px(6.0));
        if theme::icon_button(ui, Icon::Gear, "Settings", theme::MUTED).clicked() {
            app.open_settings();
        }
        if theme::icon_button(ui, Icon::Folder, "Open the recordings folder", theme::MUTED).clicked() {
            app.engine.open_path(&app.engine.output_dir());
        }
        if theme::icon_text_button(ui, Icon::Film, "Studio", theme::TEXT).on_hover_text("Open the clip studio (its own window)").clicked() {
            match app.library.selected.clone() {
                Some(d) => app.open_studio(d),
                None => app.open_studio(std::path::PathBuf::new()),
            }
        }
        ui.add_space(px(6.0));
        let label = if app.prefs.previews { "previews on" } else { "previews off" };
        if theme::chip(ui, label, app.prefs.previews).on_hover_text("Live previews in the grid (one small FFmpeg decoder per recording)").clicked() {
            app.prefs.previews = !app.prefs.previews;
        }
    });
}
