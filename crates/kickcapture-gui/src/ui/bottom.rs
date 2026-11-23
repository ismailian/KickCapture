//! Bottom panel: FEED (events), LOGS (diagnostics), JOBS (long work with
//! steps and progress).

use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, Ui, vec2};
use tracing::Level;

use crate::{
    app::{App, BottomTab},
    engine::{FeedKind, JobState, lock},
    theme::{self, px, Weight},
};

#[derive(Debug, Default)]
pub struct BottomUi {
    pub log_filter: String,
    pub warnings_only: bool,
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let (log_total, log_warn) = app.logs.counts();
    let jobs_running = lock(&app.engine.jobs).iter().filter(|j| j.is_running()).count();
    let jobs_total = lock(&app.engine.jobs).len();
    ui.horizontal(|ui| {
        tab(ui, &mut app.bottom, BottomTab::Feed, "Feed", Some(("live", theme::CYAN_DIM)));
        tab(ui, &mut app.bottom, BottomTab::Logs, "Logs", Some((&log_total.min(9999).to_string(), if log_warn > 0 { theme::AMBER } else { theme::DIM })));
        let jt = if jobs_running > 0 { format!("{jobs_running} running") } else { jobs_total.to_string() };
        tab(ui, &mut app.bottom, BottomTab::Jobs, "Jobs", Some((&jt, if jobs_running > 0 { theme::CYAN } else { theme::DIM })));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match app.bottom {
            BottomTab::Logs => {
                if theme::ghost_button(ui, "Clear").clicked() {
                    app.logs.clear();
                }
                ui.checkbox(&mut app.bottom_ui.warnings_only, RichText::new("warnings").font(theme::font(12.0, Weight::Regular)));
                ui.add(egui::TextEdit::singleline(&mut app.bottom_ui.log_filter).hint_text("filter").desired_width(px(160.0)).font(theme::mono(11.5)));
            }
            BottomTab::Jobs => {
                if jobs_total > jobs_running && theme::ghost_button(ui, "Clear finished").clicked() {
                    app.engine.clear_finished_jobs();
                }
            }
            BottomTab::Feed => {
                ui.label(RichText::new(format!("▸ status checked every {} s", crate::engine::channels::POLL_EVERY.as_secs())).font(theme::mono(11.0)).color(theme::DIM));
            }
        });
    });
    // Underline of the tab row.
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::ZERO, theme::LINE);
    ui.add_space(px(4.0));
    match app.bottom {
        BottomTab::Feed => feed(app, ui),
        BottomTab::Logs => logs(app, ui),
        BottomTab::Jobs => jobs(app, ui),
    }
}

fn tab(ui: &mut Ui, current: &mut BottomTab, me: BottomTab, label: &str, count: Option<(&str, Color32)>) {
    let on = *current == me;
    let r = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = px(6.0);
        let text = theme::spaced(label, 11.5, if on { theme::TEXT } else { theme::MUTED }, Weight::Bold);
        let resp = ui.add(egui::Label::new(text).sense(Sense::click()));
        if let Some((c, col)) = count {
            theme::tag(ui, c, col);
        }
        resp
    });
    let resp = r.inner.on_hover_cursor(egui::CursorIcon::PointingHand);
    if on {
        let rect = r.response.rect;
        ui.painter().line_segment([rect.left_bottom() + vec2(0.0, px(4.0)), rect.right_bottom() + vec2(0.0, px(4.0))], Stroke::new(2.0, theme::CYAN));
    }
    if resp.clicked() {
        *current = me;
    }
    ui.add_space(px(14.0));
}

fn feed(app: &mut App, ui: &mut Ui) {
    let items: Vec<_> = lock(&app.engine.feed).iter().take(300).cloned().collect();
    egui::ScrollArea::vertical().id_salt("feed").auto_shrink([false, false]).show(ui, |ui| {
        if items.is_empty() {
            ui.label(RichText::new("Events appear here: channels going live, recordings starting and ending, finished jobs.").color(theme::DIM));
        }
        for it in items {
            ui.horizontal(|ui| {
                ui.label(theme::m(it.at.format("%H:%M:%S").to_string(), 12.0, theme::MUTED));
                ui.add_sized([px(120.0), px(18.0)], egui::Label::new(theme::m(it.channel.clone(), 12.0, theme::TEXT)).truncate());
                let (t, c) = match it.kind {
                    FeedKind::Live => ("LIVE", theme::GREEN),
                    FeedKind::Offline => ("OFFLINE", theme::DIM),
                    FeedKind::Recording => ("REC", theme::RED),
                    FeedKind::Finished => ("DONE", theme::CYAN),
                    FeedKind::Failed => ("ERROR", theme::RED),
                    FeedKind::Job => ("JOB", theme::CYAN_DIM),
                    FeedKind::Info => ("INFO", theme::LABEL),
                };
                ui.add_sized([px(64.0), px(18.0)], egui::Label::new(theme::m(t, 11.5, c)));
                ui.label(theme::m(it.text, 12.0, theme::TEXT_2));
            });
        }
    });
}

fn logs(app: &mut App, ui: &mut Ui) {
    let filter = app.bottom_ui.log_filter.to_lowercase();
    let warn_only = app.bottom_ui.warnings_only;
    let lines: Vec<_> = app.logs.with(|l| {
        l.iter()
            .rev()
            .filter(|x| !warn_only || x.level <= Level::WARN)
            .filter(|x| filter.is_empty() || x.message.to_lowercase().contains(&filter) || x.target.contains(&filter))
            .take(800)
            .cloned()
            .collect()
    });
    egui::ScrollArea::vertical().id_salt("logs").auto_shrink([false, false]).show(ui, |ui| {
        for l in lines {
            ui.horizontal(|ui| {
                ui.label(theme::m(l.at.format("%H:%M:%S").to_string(), 11.5, theme::MUTED));
                let (lv, c) = match l.level {
                    Level::ERROR => ("ERROR", theme::RED),
                    Level::WARN => ("WARN", theme::AMBER),
                    Level::INFO => ("INFO", theme::CYAN_DIM),
                    _ => ("DEBUG", theme::DIM),
                };
                ui.add_sized([px(46.0), px(16.0)], egui::Label::new(theme::m(lv, 11.0, c)));
                ui.add_sized([px(70.0), px(16.0)], egui::Label::new(theme::m(l.target.clone(), 11.0, theme::LABEL)).truncate());
                ui.add(egui::Label::new(theme::m(l.message.clone(), 11.5, theme::TEXT_2)).truncate()).on_hover_text(&l.message);
            });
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
    if jobs.iter().any(|j| j.state == JobState::Running) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    egui::ScrollArea::vertical().id_salt("jobs").auto_shrink([false, false]).show(ui, |ui| {
        if jobs.is_empty() {
            ui.label(RichText::new("No jobs yet. Clip it, Inspect, Recover, Render and Publish run here.").color(theme::DIM));
        }
        for j in jobs {
            egui::Frame::new().fill(theme::ELEV).stroke(Stroke::new(1.0, theme::LINE_2)).corner_radius(6).inner_margin(10).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (t, c) = match &j.state {
                        JobState::Running => ("RUNNING", theme::CYAN),
                        JobState::Done => ("DONE", theme::GREEN),
                        JobState::Failed(_) => ("FAILED", theme::RED),
                        JobState::Cancelled => ("CANCELLED", theme::DIM),
                    };
                    theme::tag(ui, t, c);
                    ui.label(RichText::new(j.kind).font(theme::font(13.0, Weight::Bold)));
                    ui.label(theme::m(j.title.clone(), 12.0, theme::TEXT_2));
                    ui.label(theme::m(kickcapture_core::util::format_hms(j.elapsed), 11.5, theme::MUTED));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if j.state == JobState::Running {
                            if theme::danger_button(ui, "Cancel").clicked() {
                                app.engine.cancel_job(j.id);
                            }
                        } else if j.target.is_dir() && theme::ghost_button(ui, "Show").clicked() {
                            let dir = crate::engine::jobs::library_dir(&j.target).to_path_buf();
                            app.library.selected = Some(dir);
                        }
                    });
                });
                // Steps: ● Transcribe — ● Find moments — ○ Cut clips — ○ Render
                if j.steps.len() > 1 {
                    ui.horizontal(|ui| {
                        for (i, s) in j.steps.iter().enumerate() {
                            let done = i < j.step || j.state == JobState::Done;
                            let cur = i == j.step && j.state == JobState::Running;
                            let color = if done { theme::CYAN } else if cur { theme::TEXT } else { theme::DIM };
                            let (r, _) = ui.allocate_exact_size(vec2(px(10.0), px(14.0)), Sense::hover());
                            if done || cur {
                                theme::dot(ui.painter(), r.center(), if done { theme::CYAN } else { theme::AMBER }, 3.0);
                            } else {
                                ui.painter().circle_stroke(r.center(), px(3.0), Stroke::new(1.0, theme::DIM));
                            }
                            ui.label(RichText::new(format!("{}. {s}", i + 1)).font(theme::font(12.0, if cur { Weight::SemiBold } else { Weight::Regular })).color(color));
                            if i + 1 < j.steps.len() {
                                ui.label(RichText::new("—").color(theme::LINE_3));
                            }
                        }
                    });
                }
                if let Some(p) = &j.progress {
                    let frac = if p.total == 0 { 0.0 } else { p.done as f32 / p.total as f32 };
                    ui.horizontal(|ui| {
                        let label = if p.unit == "‰" { format!("{} {:.0}%", p.stage, frac * 100.0) } else { format!("{} {}/{} {}", p.stage, p.done, p.total, p.unit) };
                        ui.label(theme::m(label, 11.5, theme::TEXT_2));
                    });
                    theme::meter(ui, frac, theme::CYAN);
                }
                for l in &j.last {
                    let color = if l.starts_with('!') { theme::AMBER } else { theme::MUTED };
                    ui.add(egui::Label::new(theme::m(l.clone(), 11.5, color)).truncate());
                }
                if let JobState::Failed(e) = &j.state {
                    ui.label(RichText::new(e).color(theme::RED_TEXT).font(theme::font(12.0, Weight::Regular)));
                }
            });
            ui.add_space(px(6.0));
        }
    });
}
