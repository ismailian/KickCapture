//! Right pane: the library (finished recordings), the selected recording
//! and its pipeline: what is done, what comes next, one click each.

use std::path::PathBuf;

use eframe::egui::{self, Align2, Color32, CornerRadius, Pos2, RichText, Sense, Ui, vec2};
use kickcapture_core::{
    recorder::RecordingStatus,
    util::{format_bytes, format_hms, secs_f64},
};

use crate::{
    app::{App, BottomTab},
    engine::{LibraryEntry, lock},
    theme::{self, Icon, Weight, pad, px},
};

#[derive(Debug, Default)]
pub struct LibraryUi {
    pub selected: Option<PathBuf>,
    pub filter: String,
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

pub fn show(app: &mut App, ui: &mut Ui) {
    let (entries, scanning, error) = {
        let l = lock(&app.engine.library);
        (l.entries.clone(), l.scanning, l.error.clone())
    };
    theme::pane_header(ui, "Library", |ui| {
        if theme::icon_button(ui, Icon::Refresh, "Scan the recordings folder again", theme::MUTED).clicked() {
            app.engine.rescan_library();
        }
        if theme::icon_button(ui, Icon::Folder, "Open the recordings folder", theme::MUTED).clicked() {
            app.engine.open_path(&app.engine.output_dir());
        }
        if scanning {
            ui.label(theme::note("scanning…"));
        }
    });
    let selected = app.library.selected.clone().and_then(|d| entries.iter().find(|e| e.dir == d).cloned());

    egui::ScrollArea::vertical().id_salt("library").auto_shrink([false, false]).show(ui, |ui| {
        let total: u64 = entries.iter().map(|e| e.bytes).sum();
        if theme::group(ui, "recordings", Some(Icon::Library), "Recordings", true, |ui| {
            ui.label(theme::note(format!("{} · {}", entries.len(), format_bytes(total))));
        }) {
            theme::row(ui, px(32.0), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut app.library.filter)
                        .hint_text(RichText::new("filter by channel or title").color(theme::DIM))
                        .font(theme::font(13.5, Weight::Regular))
                        .margin(vec2(px(8.0), px(5.0)))
                        .desired_width(f32::INFINITY),
                );
            });
            ui.add_space(px(4.0));
            if let Some(e) = &error {
                theme::row(ui, px(24.0), |ui| ui.label(RichText::new(e).color(theme::RED_TEXT)));
            }
            if entries.is_empty() {
                theme::note_row(ui, "No recordings yet. Finished recordings appear here.");
            }
            let filter = app.library.filter.to_lowercase();
            for e in entries.iter().filter(|e| filter.is_empty() || e.channel.to_lowercase().contains(&filter) || e.title.as_deref().unwrap_or("").to_lowercase().contains(&filter)).take(200) {
                row(app, ui, e);
            }
        }
        theme::group_end(ui);

        if let Some(e) = selected {
            detail(app, ui, &e);
        }
    });
}

/// `classybeef            Nov 23 20:14`
/// `  1:00 · 26.7 MB · 1 clip, 0 kept`
fn row(app: &mut App, ui: &mut Ui, e: &LibraryEntry) {
    let selected = app.library.selected.as_ref() == Some(&e.dir);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), px(46.0)), Sense::click());
    let p = ui.painter_at(rect);
    let bg = if selected { theme::TINT_CYAN } else if resp.hovered() { theme::ELEV } else { Color32::TRANSPARENT };
    p.rect_filled(rect.shrink2(vec2(px(6.0), 1.0)), CornerRadius::same(4), bg);
    let x0 = rect.left() + pad();
    let y1 = rect.top() + px(15.0);
    theme::dot(&p, Pos2::new(x0 + px(4.0), y1), status_color(e.status, e.missing), 4.0);
    p.text(Pos2::new(x0 + px(16.0), y1), Align2::LEFT_CENTER, &e.channel, theme::mono(14.0), theme::TEXT);
    let when = e.started_at.map(|t| t.with_timezone(&chrono::Local).format("%b %d %H:%M").to_string()).unwrap_or_default();
    p.text(Pos2::new(rect.right() - pad(), y1), Align2::RIGHT_CENTER, when, theme::mono(12.5), theme::MUTED);
    let clips = match e.clips.len() {
        0 => String::new(),
        1 => format!(" · 1 clip, {} kept", e.kept()),
        n => format!(" · {n} clips, {} kept", e.kept()),
    };
    let line = format!("{} · {}{clips}", format_hms(secs_f64(e.duration)), format_bytes(e.bytes));
    p.text(Pos2::new(x0 + px(16.0), rect.top() + px(32.0)), Align2::LEFT_CENTER, line, theme::font(12.5, Weight::Regular), theme::MUTED);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(e.title.clone().unwrap_or_default());
    if resp.clicked() {
        app.library.selected = Some(e.dir.clone());
    }
    if resp.double_clicked() {
        app.open_studio(e.dir.clone());
    }
    let dir = e.dir.clone();
    let clippable = e.clippable();
    let has_transcript = e.has_transcript;
    resp.context_menu(|ui| {
        if ui.add_enabled(clippable, egui::Button::new("Clip it…")).clicked() {
            app.dialogs.open_clip(&dir);
            ui.close();
        }
        if ui.button("Open in the studio").clicked() {
            app.open_studio(dir.clone());
            ui.close();
        }
        if ui.add_enabled(has_transcript, egui::Button::new("Show transcript")).on_disabled_hover_text("No transcript yet: Clip it with AI makes one").clicked() {
            app.dialogs.open_transcript(&dir);
            ui.close();
        }
        ui.separator();
        if ui.button("Inspect").clicked() {
            app.engine.inspect_job(&dir);
            app.bottom = BottomTab::Logs;
            ui.close();
        }
        if ui.button("Verify checksums").clicked() {
            app.engine.verify_job(&dir);
            app.bottom = BottomTab::Logs;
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
}

/// One pipeline step: check or empty circle, label, value.
fn step(ui: &mut Ui, done: bool, label: &str, value: &str) {
    theme::row(ui, px(28.0), |ui| {
        let (r, _) = ui.allocate_exact_size(vec2(px(16.0), px(16.0)), Sense::hover());
        let p = ui.painter();
        if done {
            p.circle_filled(r.center(), px(8.0), theme::TINT_CYAN_2);
            theme::paint_icon(p, r.shrink(px(3.0)), Icon::Check, theme::CYAN);
        } else {
            p.circle_stroke(r.center(), px(7.0), egui::Stroke::new(1.2, theme::LINE_3));
        }
        ui.label(RichText::new(label).font(theme::font(14.5, Weight::Regular)).color(if done { theme::TEXT } else { theme::MUTED }));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(theme::m(value, 13.0, if done { theme::TEXT_2 } else { theme::DIM }));
        });
    });
}

fn detail(app: &mut App, ui: &mut Ui, e: &LibraryEntry) {
    let color = status_color(e.status, e.missing);
    if theme::group(ui, "recording", Some(Icon::Film), "Recording", true, |ui| {
        theme::tag(ui, e.status.label(), color);
    }) {
        theme::row(ui, px(24.0), |ui| {
            ui.add(egui::Label::new(RichText::new(e.title.clone().unwrap_or_else(|| e.channel.clone())).font(theme::font(14.5, Weight::Medium)).color(theme::TEXT)).truncate())
                .on_hover_text(e.title.clone().unwrap_or_default());
        });
        theme::kv(ui, "Channel", theme::val_mono(&e.channel));
        if let Some(c) = &e.category {
            theme::kv(ui, "Category", theme::val(c));
        }
        theme::kv(ui, "Duration", theme::val_mono(format_hms(secs_f64(e.duration))));
        theme::kv(ui, "Size", theme::val_mono(format_bytes(e.bytes)));
        theme::kv(ui, "Segments", theme::m(format!("{} · {} missing", e.segments, e.missing), 14.0, if e.missing > 0 { theme::AMBER } else { theme::TEXT }));
        if let Some(r) = &e.end_reason {
            theme::kv(ui, "Ended", theme::val(r));
        }
    }
    theme::group_end(ui);

    let done = [e.status.is_terminal() && e.has_output, e.has_transcript, e.has_highlights, !e.clips.is_empty(), e.kept() > 0, e.rendered() > 0, e.published() > 0];
    let n = done.iter().filter(|d| **d).count();
    if theme::group(ui, "pipeline", Some(Icon::Bolt), "Pipeline", true, |ui| {
        ui.label(theme::note(format!("{n}/7")));
    }) {
        step(ui, done[0], "Recorded", if e.has_chat { "video + chat" } else { "video" });
        step(ui, done[1], "Transcript", if e.has_transcript { "whole stream" } else { "–" });
        step(ui, done[2], "AI moments", if e.has_highlights { "analysed" } else { "–" });
        step(ui, done[3], "Clips", &e.clips.len().to_string());
        step(ui, done[4], "Reviewed", &format!("{} kept", e.kept()));
        step(ui, done[5], "Rendered", &e.rendered().to_string());
        step(ui, done[6], "Published", &e.published().to_string());
        ui.add_space(px(8.0));
        let busy = app.engine.job_running_on(&e.dir);
        theme::row(ui, px(36.0), |ui| {
            if e.needs_recovery() {
                if theme::wide_primary(ui, "Recover", !busy).on_hover_text("Repair from the journal, resume if still live, assemble").clicked() {
                    app.dialogs.open_recover(&e.dir);
                }
            } else {
                let label = if e.clips.is_empty() { "Clip it" } else { "Clip again" };
                if theme::wide_primary(ui, label, !busy && e.clippable())
                    .on_hover_text("Transcribe, find the moments with AI, cut and render 9:16 Shorts")
                    .clicked()
                {
                    app.dialogs.open_clip(&e.dir);
                }
            }
        });
        if busy {
            theme::row(ui, px(24.0), |ui| ui.label(RichText::new("A job is running on this recording (see Jobs).").font(theme::font(12.5, Weight::Regular)).color(theme::CYAN)));
        }
        ui.add_space(px(4.0));
        theme::row(ui, px(34.0), |ui| {
            if !e.clips.is_empty() && theme::icon_text_button(ui, Icon::Film, "Studio", theme::TEXT).clicked() {
                app.open_studio(e.dir.clone());
            }
            if e.kept() > 0 && theme::icon_text_button(ui, Icon::Scissors, "Render kept", theme::TEXT).clicked() {
                app.dialogs.open_render(&e.dir, true);
            }
            if theme::icon_text_button(ui, Icon::Folder, "Folder", theme::TEXT).clicked() {
                app.engine.open_path(&e.dir);
            }
        });
        theme::row(ui, px(34.0), |ui| {
            if theme::ghost_button(ui, "Inspect").clicked() {
                app.engine.inspect_job(&e.dir);
                app.bottom = BottomTab::Logs;
            }
            if theme::ghost_button(ui, "Verify").clicked() {
                app.engine.verify_job(&e.dir);
                app.bottom = BottomTab::Logs;
            }
            if !e.needs_recovery() && theme::ghost_button(ui, "Recover").clicked() {
                app.dialogs.open_recover(&e.dir);
            }
        });
    }
    theme::group_end(ui);
}
