//! The status bar along the bottom of the window.

use eframe::egui::{self, Align, Color32, Layout, RichText, Ui, vec2};

use crate::{
    app::App,
    engine::{MAX_SLOTS, lock},
    theme::{self, Weight, px},
};

/// A status item: dot then text (also inside right-to-left rows).
fn item(ui: &mut Ui, dot: Option<Color32>, text: &str, color: Color32) {
    let rtl = ui.layout().prefer_right_to_left();
    let draw_dot = |ui: &mut Ui| {
        if let Some(c) = dot {
            let (r, _) = ui.allocate_exact_size(vec2(px(8.0), px(8.0)), egui::Sense::hover());
            theme::dot(ui.painter(), r.center(), c, 3.5);
        }
    };
    if rtl {
        ui.add_space(px(10.0));
        ui.label(RichText::new(text).font(theme::font(12.5, Weight::Regular)).color(color));
        draw_dot(ui);
    } else {
        draw_dot(ui);
        ui.label(RichText::new(text).font(theme::font(12.5, Weight::Regular)).color(color));
        ui.add_space(px(10.0));
    }
}

pub fn show(app: &mut App, ui: &mut Ui) {
    ui.horizontal_centered(|ui| {
        ui.add_space(px(14.0));
        ui.spacing_mut().item_spacing.x = px(6.0);
        if app.mode == crate::app::Mode::Capture {
            let active = app.engine.active_slots();
            item(ui, Some(if active > 0 { theme::RED } else { theme::DIM }), &format!("{active}/{MAX_SLOTS} recording"), theme::TEXT_2);
            let watching = lock(&app.engine.watchers).len();
            item(ui, Some(if watching > 0 { theme::CYAN } else { theme::DIM }), &format!("{watching} watching"), theme::MUTED);
            let live = lock(&app.engine.channels).iter().filter(|c| c.status.is_live()).count();
            item(ui, None, &format!("{live} live"), theme::MUTED);
        }
        let jobs = lock(&app.engine.jobs).iter().filter(|j| j.is_running()).count();
        if jobs > 0 {
            item(ui, Some(theme::AMBER), &format!("{jobs} job{} running", if jobs == 1 { "" } else { "s" }), theme::TEXT_2);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(px(8.0));
            ui.label(theme::m(chrono::Utc::now().format("%H:%M:%S UTC").to_string(), 12.0, theme::MUTED));
            ui.add_space(px(10.0));
            let yt = lock(&app.engine.youtube).clone();
            item(ui, Some(if yt.signed_in { theme::GREEN } else { theme::DIM }), if yt.signed_in { "YouTube signed in" } else { "YouTube off" }, theme::MUTED);
            let s = app.engine.settings();
            let ai = s.openai.api_key().is_some();
            let text = if ai { format!("OpenAI · {} · {}", s.transcription.model, s.highlights.model) } else { "OpenAI: no key".into() };
            item(ui, Some(if ai { theme::GREEN } else { theme::AMBER }), &text, theme::MUTED);
            item(ui, None, &format!("v{}", env!("CARGO_PKG_VERSION")), theme::DIM);
        });
    });
}
