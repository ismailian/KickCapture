//! The status bar: brand, UTC clock and health pills.

use eframe::egui::{self, RichText, Stroke, Ui, vec2};

use crate::{
    app::{App, Page},
    engine::{MAX_SLOTS, lock},
    theme::{self, px, Icon, Weight},
};

pub fn show(app: &mut App, ui: &mut Ui) {
    ui.horizontal_centered(|ui| {
        // The mark: a ring with a glowing core.
        let (r, _) = ui.allocate_exact_size(vec2(px(26.0), px(26.0)), egui::Sense::hover());
        let p = ui.painter();
        p.circle_stroke(r.center(), px(11.0), Stroke::new(1.6, theme::CYAN));
        theme::dot(p, r.center(), theme::CYAN, 4.0);
        ui.add_space(px(4.0));
        ui.label(RichText::new("KICKCAPTURE").font(theme::font(15.0, Weight::ExtraBold)).color(theme::TEXT));
        ui.label(theme::spaced("/ control center", 10.5, theme::LABEL, Weight::SemiBold));

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = px(14.0);
            if theme::icon_button(ui, Icon::Gear, "Settings", theme::TEXT_2).clicked() {
                app.page = Page::Settings;
                app.settings.load(&app.engine);
            }
            divider(ui);
            let yt = lock(&app.engine.youtube).clone();
            pill(ui, if yt.signed_in { theme::GREEN } else if yt.client { theme::AMBER } else { theme::DIM }, "YouTube", if yt.signed_in { "signed in" } else { "off" });
            let s = app.engine.settings();
            let ai = s.openai.api_key().is_some();
            pill(ui, if ai { theme::GREEN } else { theme::AMBER }, "OpenAI", if ai { &s.highlights.model } else { "no key" });
            let running_jobs = lock(&app.engine.jobs).iter().filter(|j| j.is_running()).count();
            if running_jobs > 0 {
                pill(ui, theme::CYAN, "jobs", &running_jobs.to_string());
            }
            let watching = lock(&app.engine.watchers).len();
            pill(ui, if watching > 0 { theme::CYAN } else { theme::DIM }, "watching", &watching.to_string());
            let active = app.engine.active_slots();
            pill(ui, if active > 0 { theme::RED } else { theme::DIM }, "recording", &format!("{active}/{MAX_SLOTS}"));
            divider(ui);
            let now = chrono::Utc::now();
            ui.label(RichText::new("UTC").font(theme::mono(11.5)).color(theme::MUTED));
            ui.label(RichText::new(now.format("%H:%M:%S").to_string()).font(theme::mono_bold(12.5)).color(theme::TEXT));
        });
    });
}

fn pill(ui: &mut Ui, color: egui::Color32, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = px(5.0);
        ui.label(RichText::new(value).font(theme::mono_bold(11.5)).color(if color == theme::DIM { theme::MUTED } else { color }));
        ui.label(RichText::new(label).font(theme::font(12.0, Weight::Medium)).color(theme::TEXT_2));
        let (r, _) = ui.allocate_exact_size(vec2(px(8.0), px(8.0)), egui::Sense::hover());
        theme::dot(ui.painter(), r.center(), color, 3.0);
    });
}

fn divider(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(1.0, px(18.0)), egui::Sense::hover());
    ui.painter().rect_filled(r, 0.0, theme::LINE_2);
}
