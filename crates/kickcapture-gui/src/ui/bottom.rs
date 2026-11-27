//! Bottom pane. Recordings page: FEED (events) and LOGS (diagnostics, with
//! every job's messages). Studio: JOBS, a table with one row per job.

use eframe::egui::{self, Align, Color32, Layout, RichText, Ui};
use tracing::Level;

use crate::{
    app::{App, BottomTab},
    engine::{FeedKind, JobState, lock},
    theme::{self, Icon, Tab, Weight, px},
};

#[derive(Debug, Default)]
pub struct BottomUi {
    pub log_filter: String,
    /// Lowest level shown in LOGS (ERROR, WARN, INFO, DEBUG).
    pub log_level: Option<Level>,
    pub feed_kind: Option<FeedKind>,
}


pub fn show(app: &mut App, ui: &mut Ui) {
    let (log_total, log_warn) = app.logs.counts();
    let feed_total = lock(&app.engine.feed).len();
    theme::strip(ui, |ui| {
        let idx = match app.bottom {
            BottomTab::Feed => 0,
            BottomTab::Logs => 1,
        };
        let items = [
            Tab { icon: Some(Icon::List), label: "Feed", badge: (feed_total > 0).then(|| (feed_total.min(999).to_string(), theme::MUTED)) },
            Tab { icon: Some(Icon::Bolt), label: "Logs", badge: (log_warn > 0).then(|| (log_warn.min(999).to_string(), theme::AMBER)).or_else(|| (log_total > 0).then(|| (log_total.min(9999).to_string(), theme::MUTED))) },
        ];
        if let Some(i) = theme::tabs(ui, &items, idx) {
            app.bottom = [BottomTab::Feed, BottomTab::Logs][i];
        }
    });
    match app.bottom {
        BottomTab::Feed => feed(app, ui),
        BottomTab::Logs => logs(app, ui),
    }
}

/// The filter row under the tabs.
pub(super) fn chips_row(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.add_space(px(6.0));
    theme::row(ui, px(28.0), |ui| {
        ui.spacing_mut().item_spacing.x = px(6.0);
        add(ui);
    });
    ui.add_space(px(4.0));
}

fn kind_style(k: FeedKind) -> (&'static str, Color32) {
    match k {
        FeedKind::Live => ("LIVE", theme::GREEN),
        FeedKind::Offline => ("OFFLINE", theme::DIM),
        FeedKind::Recording => ("REC", theme::RED_TEXT),
        FeedKind::Finished => ("DONE", theme::CYAN),
        FeedKind::Failed => ("ERROR", theme::RED_TEXT),
        FeedKind::Job => ("JOB", theme::BLUE),
        FeedKind::Info => ("INFO", theme::MUTED),
    }
}

fn feed(app: &mut App, ui: &mut Ui) {
    chips_row(ui, |ui| {
        // A narrow pane scrolls these sideways (wheel / drag) rather than hiding the last ones.
        egui::ScrollArea::horizontal().id_salt("feed-chips").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                if theme::chip(ui, "all", app.bottom_ui.feed_kind.is_none()).clicked() {
                    app.bottom_ui.feed_kind = None;
                }
                for k in [FeedKind::Live, FeedKind::Recording, FeedKind::Finished, FeedKind::Failed, FeedKind::Job] {
                    let (t, c) = kind_style(k);
                    if theme::chip_dot(ui, &t.to_lowercase(), app.bottom_ui.feed_kind == Some(k), Some(c), None).clicked() {
                        app.bottom_ui.feed_kind = if app.bottom_ui.feed_kind == Some(k) { None } else { Some(k) };
                    }
                }
            });
        });
    });
    let filter = app.bottom_ui.feed_kind;
    let items: Vec<_> = lock(&app.engine.feed).iter().filter(|i| filter.is_none_or(|k| i.kind == k)).take(400).cloned().collect();
    egui::ScrollArea::vertical().id_salt("feed").auto_shrink([false, false]).show(ui, |ui| {
        if items.is_empty() {
            theme::note_row(ui, "Events appear here: channels going live, recordings starting and ending, finished jobs.");
        }
        for it in items {
            theme::row(ui, px(24.0), |ui| {
                ui.spacing_mut().item_spacing.x = px(14.0);
                ui.label(theme::m(it.at.format("%H:%M:%S").to_string(), 13.0, theme::MUTED));
                let (t, c) = kind_style(it.kind);
                theme::cell(ui, px(58.0), theme::m(t, 12.5, c));
                theme::cell(ui, px(96.0), theme::m(it.channel.clone(), 13.0, theme::CYAN_LIT));
                ui.add(egui::Label::new(theme::m(it.text, 13.0, theme::TEXT_2)).truncate());
            });
        }
    });
}

fn level_style(l: Level) -> (&'static str, Color32) {
    match l {
        Level::ERROR => ("ERR", theme::RED_TEXT),
        Level::WARN => ("WARN", theme::AMBER),
        Level::INFO => ("INFO", theme::BLUE),
        _ => ("DBG", theme::DIM),
    }
}

fn logs(app: &mut App, ui: &mut Ui) {
    chips_row(ui, |ui| {
        if theme::chip(ui, "all", app.bottom_ui.log_level.is_none()).clicked() {
            app.bottom_ui.log_level = None;
        }
        for l in [Level::ERROR, Level::WARN, Level::INFO, Level::DEBUG] {
            let (t, c) = level_style(l);
            if theme::chip_dot(ui, t, app.bottom_ui.log_level == Some(l), None, Some(c)).on_hover_text("This level and more severe").clicked() {
                app.bottom_ui.log_level = Some(l);
            }
        }
        ui.add(egui::TextEdit::singleline(&mut app.bottom_ui.log_filter).hint_text("filter…").desired_width(px(160.0)).font(theme::mono(12.5)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if theme::ghost_button(ui, "Clear").clicked() {
                app.logs.clear();
            }
        });
    });
    let filter = app.bottom_ui.log_filter.to_lowercase();
    let max = app.bottom_ui.log_level;
    let lines: Vec<_> = app.logs.with(|l| {
        l.iter()
            .rev()
            .filter(|x| max.is_none_or(|m| x.level <= m))
            .filter(|x| filter.is_empty() || x.message.to_lowercase().contains(&filter) || x.target.contains(&filter))
            .take(800)
            .cloned()
            .collect()
    });
    egui::ScrollArea::vertical().id_salt("logs").auto_shrink([false, false]).show(ui, |ui| {
        for l in lines {
            let (resp, _) = theme::row(ui, px(24.0), |ui| {
                ui.spacing_mut().item_spacing.x = px(14.0);
                ui.label(theme::m(l.at.format("%H:%M:%S%.3f").to_string(), 13.0, theme::MUTED));
                theme::cell(ui, px(80.0), theme::m(l.target.clone(), 13.0, theme::CYAN_LIT));
                let (lv, c) = level_style(l.level);
                theme::cell(ui, px(40.0), theme::m(lv, 12.5, c));
                ui.add(egui::Label::new(theme::m(l.message.clone(), 13.0, if l.level <= Level::WARN { c } else { theme::TEXT_2 })).truncate());
            });
            resp.on_hover_text(&l.message);
        }
    });
}

/// The Studio's bottom pane: one row per job (`channel · recording ·
/// state · time`). Each job's messages go to LOGS (target `job`).
pub fn jobs(app: &mut App, ui: &mut Ui) {
    struct Row {
        id: u64,
        channel: String,
        stamp: String,
        state: String,
        color: Color32,
        running: bool,
        error: Option<String>,
        elapsed: std::time::Duration,
        dir: Option<std::path::PathBuf>,
    }
    let rows: Vec<Row> = lock(&app.engine.jobs)
        .iter()
        .rev()
        .map(|j| {
            let (channel, stamp, dir) = recording_of(&j.target);
            let what = if j.state == JobState::Running {
                let step = j.steps.get(j.step).copied().filter(|_| j.steps.len() > 1).map(str::to_owned).or_else(|| j.progress.as_ref().map(|p| p.stage.clone()));
                let pct = j.progress.as_ref().filter(|p| p.total > 0).map(|p| if p.unit == "‰" || p.unit.is_empty() { format!(" · {:.0}%", p.done as f64 * 100.0 / p.total as f64) } else { format!(" · {}/{} {}", p.done, p.total, p.unit) });
                match step {
                    Some(s) => format!("{} · {s}{}", j.kind.label(), pct.unwrap_or_default()),
                    None => format!("{}{}", j.kind.label(), pct.unwrap_or_default()),
                }
            } else {
                let s = match &j.state {
                    JobState::Done => "done",
                    JobState::Failed(_) => "failed",
                    _ => "cancelled",
                };
                format!("{} · {s}", j.kind.label())
            };
            let color = match &j.state {
                JobState::Running => theme::CYAN,
                JobState::Done => theme::GREEN,
                JobState::Failed(_) => theme::RED_TEXT,
                JobState::Cancelled => theme::DIM,
            };
            Row {
                id: j.id,
                channel,
                stamp,
                state: what,
                color,
                running: j.is_running(),
                error: if let JobState::Failed(e) = &j.state { Some(e.clone()) } else { None },
                elapsed: j.ended.unwrap_or_else(std::time::Instant::now).duration_since(j.started),
                dir,
            }
        })
        .collect();
    let running = rows.iter().filter(|r| r.running).count();
    if running > 0 {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    theme::strip(ui, |ui| {
        let badge = if running > 0 { Some((running.to_string(), theme::CYAN)) } else { (!rows.is_empty()).then(|| (rows.len().to_string(), theme::MUTED)) };
        theme::tabs(ui, &[Tab { icon: Some(Icon::Refresh), label: "Jobs", badge }], 0);
        ui.add_space(px(8.0));
        let more = if app.mode == crate::app::Mode::Capture { " · details in Logs" } else { " · hover a failed one for why" };
        ui.label(theme::note(format!("{running} running · {} total{more}", rows.len())));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(px(10.0));
            if rows.len() > running && theme::small_button(ui, "Clear finished").clicked() {
                app.engine.clear_finished_jobs();
            }
        });
    });
    const CH: f32 = 150.0;
    const STAMP: f32 = 160.0;
    const TIME: f32 = 72.0;
    const ACT: f32 = 70.0;
    let cols = |ui: &mut Ui, ch: RichText, stamp: RichText, state: RichText, time: RichText| {
        ui.spacing_mut().item_spacing.x = px(14.0);
        theme::cell(ui, px(CH), ch);
        theme::cell(ui, px(STAMP), stamp);
        let state_w = (ui.available_width() - px(TIME) - px(ACT) - px(28.0)).max(px(80.0));
        let r = theme::cell(ui, state_w, state);
        theme::cell(ui, px(TIME), time);
        r
    };
    theme::row(ui, px(26.0), |ui| {
        let h = |t: &str| RichText::new(t.to_uppercase()).font(theme::font(11.5, Weight::Medium)).color(theme::LABEL);
        cols(ui, h("Channel"), h("Recording"), h("State"), h("Time"));
    });
    theme::hairline(ui);
    egui::ScrollArea::vertical().id_salt("jobs").auto_shrink([false, false]).show(ui, |ui| {
        if rows.is_empty() {
            theme::note_row(ui, if app.mode == crate::app::Mode::Studio { "No jobs yet. Renders and uploads run here." } else { "No jobs yet. Clip it, Inspect, Recover, Render and Publish run here." });
        }
        for r in rows {
            let (resp, state_resp) = theme::row(ui, px(26.0), |ui| {
                let state_resp = cols(
                    ui,
                    theme::m(r.channel.clone(), 13.0, theme::CYAN_LIT),
                    theme::m(r.stamp.clone(), 13.0, theme::TEXT_2),
                    RichText::new(&r.state).font(theme::font(13.0, Weight::Medium)).color(r.color),
                    theme::m(kickcapture_core::util::format_hms(r.elapsed), 13.0, theme::MUTED),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if r.running && theme::danger_button(ui, "Cancel").clicked() {
                        app.engine.cancel_job(r.id);
                    }
                });
                state_resp
            });
            if let Some(e) = &r.error {
                state_resp.on_hover_text(e);
            }
            if let Some(d) = &r.dir {
                let studio = app.mode == crate::app::Mode::Studio;
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(if studio { "Show this recording's clips" } else { "Show the recording in the library" }).clicked() {
                    app.library.selected = Some(d.clone());
                    if studio {
                        app.studio.open(d.clone());
                    }
                }
            }
        }
    });
}

/// `(channel, "2026-11-24 10:47:09", recording dir)` of a job target
/// (a recording or one of its clips); dashes when it is neither.
fn recording_of(target: &std::path::Path) -> (String, String, Option<std::path::PathBuf>) {
    let dir = crate::engine::jobs::library_dir(target);
    let name = |p: &std::path::Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    match (dir.parent().and_then(name), name(dir)) {
        (Some(ch), Some(stamp)) if dir.is_dir() => {
            let pretty = match stamp.split_once('_') {
                Some((d, t)) if d.len() == 10 => format!("{d} {}", t.replace('-', ":")),
                _ => stamp,
            };
            (ch, pretty, Some(dir.to_path_buf()))
        }
        _ => ("–".into(), "–".into(), None),
    }
}
