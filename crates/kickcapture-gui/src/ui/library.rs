//! Right pane: the library (finished recordings) and the selected
//! recording's pipeline: what is done, what comes next, one click each.

use std::path::PathBuf;

use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, StrokeKind, Ui, vec2};
use kickcapture_core::{
    recorder::RecordingStatus,
    util::{format_bytes, format_hms, secs_f64},
};

use crate::{
    app::App,
    engine::{LibraryEntry, lock},
    theme::{self, px, Icon, Weight},
};

#[derive(Debug, Default)]
pub struct LibraryUi {
    pub selected: Option<PathBuf>,
    pub filter: String,
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let (entries, scanning, error) = {
        let l = lock(&app.engine.library);
        (l.entries.clone(), l.scanning, l.error.clone())
    };
    ui.horizontal(|ui| {
        theme::section_label(ui, "Library");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::icon_button(ui, Icon::Refresh, "Scan the recordings folder again", theme::TEXT_2).clicked() {
                app.engine.rescan_library();
            }
            if theme::icon_button(ui, Icon::Folder, "Open the recordings folder", theme::TEXT_2).clicked() {
                app.engine.open_path(&app.engine.output_dir());
            }
            ui.label(theme::spaced(if scanning { "scanning" } else { "" }, 10.0, theme::CYAN, Weight::Bold));
        });
    });
    ui.add_space(px(4.0));
    ui.label(RichText::new(format!("{}", entries.len())).font(theme::mono_bold(30.0)).color(theme::TEXT));
    let total: u64 = entries.iter().map(|e| e.bytes).sum();
    let clips: usize = entries.iter().map(|e| e.clips.len()).sum();
    ui.label(RichText::new(format!("recordings · {} · {clips} clip{}", format_bytes(total), if clips == 1 { "" } else { "s" })).font(theme::font(12.0, Weight::Regular)).color(theme::MUTED));
    if let Some(e) = error {
        ui.label(RichText::new(e).color(theme::RED_TEXT));
    }
    ui.add_space(px(8.0));
    ui.add(egui::TextEdit::singleline(&mut app.library.filter).hint_text("filter by channel or title").font(theme::font(12.5, Weight::Regular)).desired_width(f32::INFINITY));
    ui.add_space(px(8.0));

    let selected = app.library.selected.clone().and_then(|d| entries.iter().find(|e| e.dir == d).cloned());
    let detail_h = if selected.is_some() { px(360.0) } else { 0.0 };
    let filter = app.library.filter.to_lowercase();
    egui::ScrollArea::vertical().id_salt("library-list").max_height((ui.available_height() - detail_h).max(px(140.0))).show(ui, |ui| {
        if entries.is_empty() {
            ui.label(RichText::new("No recordings yet. Finished recordings appear here.").color(theme::MUTED));
        }
        for e in entries.iter().filter(|e| filter.is_empty() || e.channel.to_lowercase().contains(&filter) || e.title.as_deref().unwrap_or("").to_lowercase().contains(&filter)) {
            row(app, ui, e);
        }
    });

    if let Some(e) = selected {
        ui.add_space(px(8.0));
        theme::hairline(ui);
        ui.add_space(px(10.0));
        egui::ScrollArea::vertical().id_salt("library-detail").show(ui, |ui| detail(app, ui, &e));
    }
}

fn status_color(s: RecordingStatus, missing: usize) -> Color32 {
    match s {
        RecordingStatus::Completed if missing == 0 => theme::GREEN,
        RecordingStatus::Completed => theme::AMBER,
        RecordingStatus::Failed => theme::RED,
        _ if s.is_terminal() => theme::AMBER,
        _ => theme::CYAN,
    }
}

fn row(app: &mut App, ui: &mut Ui, e: &LibraryEntry) {
    let selected = app.library.selected.as_ref() == Some(&e.dir);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), px(50.0)), Sense::click());
    let p = ui.painter_at(rect);
    let fill = if selected {
        theme::TINT_CYAN
    } else if resp.hovered() {
        theme::ELEV
    } else {
        Color32::TRANSPARENT
    };
    p.rect(rect, CornerRadius::same(6), fill, Stroke::new(1.0, if selected { theme::CYAN_DIM } else { Color32::TRANSPARENT }), StrokeKind::Inside);
    let color = status_color(e.status, e.missing);
    theme::dot(&p, egui::pos2(rect.left() + px(10.0), rect.top() + px(16.0)), color, 3.0);
    p.text(egui::pos2(rect.left() + px(20.0), rect.top() + px(8.0)), egui::Align2::LEFT_TOP, &e.channel, theme::font(13.0, Weight::SemiBold), theme::TEXT);
    let when = e.started_at.map(|t| t.with_timezone(&chrono::Local).format("%b %d %H:%M").to_string()).unwrap_or_default();
    p.text(egui::pos2(rect.right() - px(8.0), rect.top() + px(9.0)), egui::Align2::RIGHT_TOP, when, theme::mono(11.0), theme::MUTED);
    let line = format!(
        "{} · {}{}",
        format_hms(secs_f64(e.duration)),
        format_bytes(e.bytes),
        if e.clips.is_empty() { String::new() } else { format!(" · {} clip{}, {} kept", e.clips.len(), if e.clips.len() == 1 { "" } else { "s" }, e.kept()) }
    );
    p.text(egui::pos2(rect.left() + px(20.0), rect.top() + px(28.0)), egui::Align2::LEFT_TOP, line, theme::mono(11.0), theme::TEXT_2);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(e.title.clone().unwrap_or_default());
    if resp.clicked() {
        app.library.selected = Some(e.dir.clone());
    }
    if resp.double_clicked() {
        app.open_studio(e.dir.clone());
    }
    let dir = e.dir.clone();
    let clippable = e.clippable();
    resp.context_menu(|ui| {
        if ui.add_enabled(clippable, egui::Button::new("Clip it…")).clicked() {
            app.dialogs.open_clip(&dir);
            ui.close();
        }
        if ui.button("Open in the studio").clicked() {
            app.open_studio(dir.clone());
            ui.close();
        }
        ui.separator();
        if ui.button("Inspect").clicked() {
            app.engine.inspect_job(&dir);
            ui.close();
        }
        if ui.button("Verify checksums").clicked() {
            app.engine.verify_job(&dir);
            ui.close();
        }
        if ui.button("Recover…").clicked() {
            app.dialogs.open_recover(&dir);
            ui.close();
        }
        ui.separator();
        if ui.button("Open the folder").clicked() {
            app.engine.open_path(&dir);
            ui.close();
        }
    });
    ui.add_space(px(2.0));
}

/// One pipeline step: done / to do.
fn step(ui: &mut Ui, done: bool, label: &str, value: &str) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(px(16.0), px(16.0)), Sense::hover());
        let p = ui.painter();
        if done {
            p.circle_filled(r.center(), px(7.0), theme::TINT_CYAN_2);
            theme::paint_icon(p, r.shrink(px(3.0)), Icon::Check, theme::CYAN);
        } else {
            p.circle_stroke(r.center(), px(6.5), Stroke::new(1.2, theme::LINE_3));
        }
        ui.label(RichText::new(label).font(theme::font(12.5, Weight::Medium)).color(if done { theme::TEXT } else { theme::MUTED }));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(value).font(theme::mono(11.5)).color(if done { theme::TEXT_2 } else { theme::DIM }));
        });
    });
}

fn detail(app: &mut App, ui: &mut Ui, e: &LibraryEntry) {
    ui.horizontal(|ui| {
        theme::section_label(ui, "Recording");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            theme::tag(ui, e.status.label(), status_color(e.status, e.missing));
        });
    });
    ui.add_space(px(2.0));
    ui.label(RichText::new(e.title.clone().unwrap_or_else(|| e.channel.clone())).font(theme::font(14.0, Weight::Bold)).color(theme::TEXT));
    if let Some(c) = &e.category {
        ui.label(RichText::new(c).font(theme::font(12.0, Weight::Regular)).color(theme::MUTED));
    }
    ui.add_space(px(6.0));
    theme::kv(ui, "Duration", theme::m(format_hms(secs_f64(e.duration)), 12.0, theme::TEXT));
    theme::kv(ui, "Size", theme::m(format_bytes(e.bytes), 12.0, theme::TEXT));
    theme::kv(ui, "Segments", theme::m(format!("{} · {} missing", e.segments, e.missing), 12.0, if e.missing > 0 { theme::AMBER } else { theme::TEXT }));
    if let Some(r) = &e.end_reason {
        theme::kv(ui, "Ended", theme::m(r.chars().take(36).collect::<String>(), 11.5, theme::TEXT_2));
    }
    ui.add_space(px(10.0));
    theme::section_label(ui, "Pipeline");
    ui.add_space(px(4.0));
    step(ui, e.status.is_terminal() && e.has_output, "Recorded", if e.has_chat { "video + chat" } else { "video" });
    step(ui, e.has_transcript, "Transcript", if e.has_transcript { "whole stream" } else { "-" });
    step(ui, e.has_highlights, "AI moments", if e.has_highlights { "analysed" } else { "-" });
    step(ui, !e.clips.is_empty(), "Clips", &e.clips.len().to_string());
    step(ui, e.kept() > 0, "Reviewed", &format!("{} kept", e.kept()));
    step(ui, e.rendered() > 0, "Rendered", &e.rendered().to_string());
    step(ui, e.published() > 0, "Published", &e.published().to_string());
    ui.add_space(px(10.0));

    let busy = app.engine.job_running_on(&e.dir);
    if busy {
        ui.label(RichText::new("A job is running on this recording (see JOBS).").font(theme::font(12.0, Weight::Regular)).color(theme::CYAN));
        ui.add_space(px(4.0));
    }
    if e.needs_recovery() {
        if theme::primary_button(ui, "Recover", !busy).on_hover_text("Repair from the journal, resume if still live, assemble").clicked() {
            app.dialogs.open_recover(&e.dir);
        }
    } else {
        let label = if e.clips.is_empty() { "Clip it" } else { "Clip again" };
        let r = ui.add_enabled_ui(!busy && e.clippable(), |ui| {
            ui.add_sized([ui.available_width(), px(34.0)], egui::Button::new(theme::spaced(label, 12.0, theme::ON_ACCENT, Weight::Bold)).fill(theme::CYAN).corner_radius(theme::RADIUS))
        });
        if r.inner.on_hover_text("Transcribe, find the moments with AI, cut and render 9:16 Shorts").clicked() {
            app.dialogs.open_clip(&e.dir);
        }
    }
    ui.add_space(px(6.0));
    ui.horizontal_wrapped(|ui| {
        if !e.clips.is_empty() && theme::icon_text_button(ui, Icon::Film, "Studio", theme::TEXT).clicked() {
            app.open_studio(e.dir.clone());
        }
        if e.kept() > 0 && theme::icon_text_button(ui, Icon::Film, "Render kept", theme::TEXT).clicked() {
            app.dialogs.open_render(&e.dir, true);
        }
        if theme::ghost_button(ui, "Inspect").clicked() {
            app.engine.inspect_job(&e.dir);
            app.bottom = crate::app::BottomTab::Jobs;
        }
        if theme::ghost_button(ui, "Verify").clicked() {
            app.engine.verify_job(&e.dir);
            app.bottom = crate::app::BottomTab::Jobs;
        }
        if !e.needs_recovery() && theme::ghost_button(ui, "Recover").clicked() {
            app.dialogs.open_recover(&e.dir);
        }
        if theme::icon_button(ui, Icon::Folder, "Open the folder", theme::TEXT_2).clicked() {
            app.engine.open_path(&e.dir);
        }
    });
}
