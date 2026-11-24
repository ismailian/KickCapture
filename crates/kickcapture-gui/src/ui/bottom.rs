//! Bottom pane: FEED (events), LOGS (diagnostics), JOBS (long work with
//! steps and progress). A tab strip, a filter-chip row, dense rows.

use eframe::egui::{self, Align, Color32, Layout, RichText, Sense, Stroke, Ui, vec2};
use tracing::Level;

use crate::{
    app::{App, BottomTab},
    engine::{FeedKind, JobState, lock},
    theme::{self, Icon, Tab, Weight, pad, px},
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
    let (jobs_running, jobs_total) = {
        let j = lock(&app.engine.jobs);
        (j.iter().filter(|j| j.is_running()).count(), j.len())
    };
    let feed_total = lock(&app.engine.feed).len();
    theme::strip(ui, |ui| {
        let idx = match app.bottom {
            BottomTab::Feed => 0,
            BottomTab::Logs => 1,
            BottomTab::Jobs => 2,
        };
        let items = [
            Tab { icon: Some(Icon::List), label: "Feed", badge: (feed_total > 0).then(|| (feed_total.min(999).to_string(), theme::MUTED)) },
            Tab { icon: Some(Icon::Bolt), label: "Logs", badge: (log_warn > 0).then(|| (log_warn.min(999).to_string(), theme::AMBER)).or_else(|| (log_total > 0).then(|| (log_total.min(9999).to_string(), theme::MUTED))) },
            Tab {
                icon: Some(Icon::Refresh),
                label: "Jobs",
                badge: if jobs_running > 0 { Some((jobs_running.to_string(), theme::CYAN)) } else { (jobs_total > 0).then(|| (jobs_total.to_string(), theme::MUTED)) },
            },
        ];
        if let Some(i) = theme::tabs(ui, &items, idx) {
            app.bottom = [BottomTab::Feed, BottomTab::Logs, BottomTab::Jobs][i];
        }
    });
    match app.bottom {
        BottomTab::Feed => feed(app, ui),
        BottomTab::Logs => logs(app, ui),
        BottomTab::Jobs => jobs(app, ui),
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

fn jobs(app: &mut App, ui: &mut Ui) {
    struct JobView {
        id: u64,
        kind: &'static str,
        title: String,
        state: JobState,
        steps: Vec<&'static str>,
        step: usize,
        progress: Option<crate::engine::jobs::JobProgress>,
        last: Vec<String>,
        elapsed: std::time::Duration,
        target: std::path::PathBuf,
    }
    let jobs: Vec<JobView> = lock(&app.engine.jobs)
        .iter()
        .rev()
        .map(|j| JobView {
            id: j.id,
            kind: j.kind.label(),
            title: j.title.clone(),
            state: j.state.clone(),
            steps: j.steps.clone(),
            step: j.step,
            progress: j.progress.clone(),
            last: j.lines.iter().rev().take(4).rev().cloned().collect(),
            elapsed: j.ended.unwrap_or_else(std::time::Instant::now).duration_since(j.started),
            target: j.target.clone(),
        })
        .collect();
    let running = jobs.iter().filter(|j| j.state == JobState::Running).count();
    if running > 0 {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    chips_row(ui, |ui| {
        ui.label(theme::note(format!("{running} running · {} total", jobs.len())));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if jobs.len() > running && theme::ghost_button(ui, "Clear finished").clicked() {
                app.engine.clear_finished_jobs();
            }
        });
    });
    egui::ScrollArea::vertical().id_salt("jobs").auto_shrink([false, false]).show(ui, |ui| {
        if jobs.is_empty() {
            theme::note_row(ui, "No jobs yet. Clip it, Inspect, Recover, Render and Publish run here.");
        }
        for j in jobs {
            egui::Frame::new()
                .fill(theme::ELEV)
                .stroke(Stroke::new(1.0, theme::LINE))
                .corner_radius(6)
                .inner_margin(egui::Margin::same(px(10.0) as i8))
                .outer_margin(egui::Margin { left: pad() as i8, right: pad() as i8, top: 0, bottom: px(8.0) as i8 })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (t, c) = match &j.state {
                            JobState::Running => ("running", theme::CYAN),
                            JobState::Done => ("done", theme::GREEN),
                            JobState::Failed(_) => ("failed", theme::RED_TEXT),
                            JobState::Cancelled => ("cancelled", theme::DIM),
                        };
                        theme::tag(ui, t, c);
                        ui.label(RichText::new(j.kind).font(theme::font(14.0, Weight::SemiBold)));
                        ui.label(theme::m(j.title.clone(), 13.0, theme::TEXT_2));
                        ui.label(theme::m(kickcapture_core::util::format_hms(j.elapsed), 12.5, theme::MUTED));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if j.state == JobState::Running {
                                if theme::danger_button(ui, "Cancel").clicked() {
                                    app.engine.cancel_job(j.id);
                                }
                            } else if j.target.is_dir() && theme::ghost_button(ui, "Show").clicked() {
                                app.library.selected = Some(crate::engine::jobs::library_dir(&j.target).to_path_buf());
                            }
                        });
                    });
                    if j.steps.len() > 1 {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = px(6.0);
                            for (i, s) in j.steps.iter().enumerate() {
                                let done = i < j.step || j.state == JobState::Done;
                                let cur = i == j.step && j.state == JobState::Running;
                                let (r, _) = ui.allocate_exact_size(vec2(px(14.0), px(14.0)), Sense::hover());
                                if done {
                                    theme::paint_icon(ui.painter(), r, Icon::Check, theme::CYAN);
                                } else if cur {
                                    theme::dot(ui.painter(), r.center(), theme::AMBER, 4.0);
                                } else {
                                    ui.painter().circle_stroke(r.center(), px(4.0), Stroke::new(1.0, theme::DIM));
                                }
                                let color = if done { theme::TEXT_2 } else if cur { theme::TEXT } else { theme::DIM };
                                ui.label(RichText::new(*s).font(theme::font(13.0, if cur { Weight::Medium } else { Weight::Regular })).color(color));
                                if i + 1 < j.steps.len() {
                                    ui.label(RichText::new("—").color(theme::LINE_3));
                                }
                            }
                        });
                    }
                    if let Some(p) = &j.progress {
                        let frac = if p.total == 0 { 0.0 } else { p.done as f32 / p.total as f32 };
                        let label = if p.unit == "‰" { format!("{} · {:.0}%", p.stage, frac * 100.0) } else { format!("{} · {}/{} {}", p.stage, p.done, p.total, p.unit) };
                        ui.label(theme::m(label, 12.5, theme::TEXT_2));
                        theme::meter(ui, frac, theme::CYAN);
                    }
                    for l in &j.last {
                        let color = if l.starts_with('!') { theme::AMBER } else { theme::MUTED };
                        ui.add(egui::Label::new(theme::m(l.clone(), 12.5, color)).truncate()).on_hover_text(l);
                    }
                    if let JobState::Failed(e) = &j.state {
                        ui.add(egui::Label::new(RichText::new(e).color(theme::RED_TEXT).font(theme::font(13.0, Weight::Regular))).wrap());
                    }
                });
        }
    });
}
