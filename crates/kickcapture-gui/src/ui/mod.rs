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
pub mod topbar;

use eframe::egui::{self, Align, Layout, RichText, Stroke, Ui};

use crate::{
    app::{App, Page},
    engine::MAX_SLOTS,
    theme::{self, Icon, Weight, px},
};

/// The centre's tab header (like a terminal tab): what is shown, plus its
/// controls on the right.
pub fn center_header(app: &mut App, ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), px(40.0)), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, theme::TAB_BG);
    ui.painter().line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, theme::LINE));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(px(14.0), 0.0))).layout(Layout::left_to_right(Align::Center)));
    let ui = &mut child;
    let (icon, title) = match app.page {
        Page::Grid => (Icon::Grid, "Recordings".to_owned()),
        Page::Studio => (
            Icon::Film,
            app.studio.recording.as_ref().map(|d| format!("Studio · {}", crate::engine::jobs::short_name(d))).unwrap_or_else(|| "Studio".into()),
        ),
    };
    let (r, _) = ui.allocate_exact_size(egui::vec2(px(16.0), px(16.0)), egui::Sense::hover());
    theme::paint_icon(ui.painter(), r, icon, theme::MUTED);
    ui.label(RichText::new(title).font(theme::font(14.0, Weight::Regular)).color(theme::TEXT));
    if app.page == Page::Grid {
        let active = app.engine.active_slots();
        ui.add_space(px(10.0));
        let (r, _) = ui.allocate_exact_size(egui::vec2(px(10.0), px(10.0)), egui::Sense::hover());
        theme::dot(ui.painter(), r.center(), if active > 0 { theme::RED } else { theme::DIM }, 4.0);
        ui.label(theme::m(format!("{active}/{MAX_SLOTS} recording"), 12.5, if active > 0 { theme::TEXT_2 } else { theme::MUTED }));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if app.prefs.previews { "previews on" } else { "previews off" };
            if theme::chip(ui, label, app.prefs.previews).on_hover_text("Live previews in the grid (one small FFmpeg decoder per recording)").clicked() {
                app.prefs.previews = !app.prefs.previews;
            }
        });
    }
}
