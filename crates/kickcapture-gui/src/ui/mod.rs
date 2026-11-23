//! The panels.

pub mod bottom;
pub mod channels;
pub mod chat;
pub mod dialogs;
pub mod grid;
pub mod library;
pub mod settings;
pub mod studio;
pub mod topbar;

use eframe::egui::{self, RichText, Ui};

use crate::{
    app::{App, Page},
    engine::MAX_SLOTS,
    theme::{self, px, Weight},
};

/// `● LIVE · 2 RECORDING · 3×2 GRID` and the page switch.
pub fn center_header(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        let active = app.engine.active_slots();
        let (r, _) = ui.allocate_exact_size(egui::vec2(px(10.0), px(16.0)), egui::Sense::hover());
        let live = active > 0;
        theme::dot(ui.painter(), r.center(), if live { theme::RED } else { theme::DIM }, 3.5);
        ui.label(theme::spaced(if live { "live" } else { "idle" }, 11.0, if live { theme::RED_TEXT } else { theme::MUTED }, Weight::Bold));
        ui.label(RichText::new("·").color(theme::DIM));
        ui.label(theme::spaced(&format!("{active} recording"), 11.0, theme::TEXT_2, Weight::Bold));
        ui.label(RichText::new("·").color(theme::DIM));
        ui.label(theme::spaced(&format!("{active}/{MAX_SLOTS} slots"), 11.0, theme::MUTED, Weight::Bold));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let idx = match app.page {
                Page::Grid => 0,
                Page::Studio => 1,
                Page::Settings => 2,
            };
            if let Some(i) = theme::segmented(ui, &["Recordings", "Studio", "Settings"], idx) {
                app.page = [Page::Grid, Page::Studio, Page::Settings][i];
                if app.page == Page::Settings {
                    app.settings.load(&app.engine);
                }
            }
        });
    });
}
