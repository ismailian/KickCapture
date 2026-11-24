//! The title bar: logo and name, the page tabs, actions on the right.

use eframe::egui::{self, Align, Layout, RichText, Stroke, Ui, vec2};

use crate::{
    app::{App, Page},
    theme::{self, Icon, Tab, Weight, px},
};

pub fn show(app: &mut App, ui: &mut Ui) {
    ui.horizontal_centered(|ui| {
        ui.add_space(px(14.0));
        // The mark: a ring with a core.
        let (r, _) = ui.allocate_exact_size(vec2(px(20.0), px(20.0)), egui::Sense::hover());
        let p = ui.painter();
        p.circle_stroke(r.center(), px(9.0), Stroke::new(1.6, theme::CYAN));
        p.circle_filled(r.center(), px(3.5), theme::CYAN);
        ui.add_space(px(4.0));
        ui.label(RichText::new("KickCapture").font(theme::font(15.0, Weight::SemiBold)).color(theme::TEXT));
        ui.add_space(px(18.0));
        let idx = match app.page {
            Page::Grid => 0,
            Page::Studio => 1,
        };
        let items = [
            Tab { icon: Some(Icon::Grid), label: "Recordings", badge: None },
            Tab { icon: Some(Icon::Film), label: "Studio", badge: None },
        ];
        if let Some(i) = theme::tabs(ui, &items, idx) {
            app.page = [Page::Grid, Page::Studio][i];
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(px(10.0));
            if theme::icon_button(ui, Icon::Gear, "Settings", theme::MUTED).clicked() {
                app.open_settings();
            }
            if theme::icon_button(ui, Icon::Folder, "Open the recordings folder", theme::MUTED).clicked() {
                app.engine.open_path(&app.engine.output_dir());
            }
        });
    });
}
