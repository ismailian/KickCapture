//! Left pane: channels (add, live status, record, watch) and watchers.

use std::time::Instant;

use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, StrokeKind, Ui, vec2};

use crate::{
    app::App,
    engine::{
        ChannelStatus,
        channels::STALE_AFTER,
        lock,
        slots::WatchView,
    },
    theme::{self, px, Icon, Weight},
};

#[derive(Debug, Default)]
pub struct ChannelsUi {
    pub input: String,
    pub error: Option<String>,
    pub selected: Option<String>,
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let channels = lock(&app.engine.channels).clone();
    let live = channels.iter().filter(|c| c.status.is_live()).count();
    theme::section_header(ui, "Channels", Some((&format!("{live} live"), if live > 0 { theme::RED_TEXT } else { theme::DIM })));
    ui.add_space(px(6.0));

    // The input: `> channel name`, then ADD CHANNEL (like QUERY / RUN SEARCH).
    let field = egui::TextEdit::singleline(&mut app.channels.input)
        .hint_text(RichText::new("channel name or kick.com URL").color(theme::DIM))
        .font(theme::mono(13.0))
        .margin(vec2(px(10.0), px(8.0)))
        .desired_width(f32::INFINITY);
    let resp = ui.add(field);
    let submit = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    ui.add_space(px(6.0));
    let add = ui.add_sized([ui.available_width(), px(34.0)], egui::Button::new(theme::spaced("Add channel", 12.0, theme::ON_ACCENT, Weight::Bold)).fill(theme::CYAN).corner_radius(theme::RADIUS));
    if (add.clicked() || submit) && !app.channels.input.trim().is_empty() {
        match app.engine.add_channel(&app.channels.input) {
            Ok(name) => {
                app.channels.input.clear();
                app.channels.error = None;
                app.channels.selected = Some(name);
            }
            Err(e) => app.channels.error = Some(e.to_string()),
        }
    }
    if let Some(e) = &app.channels.error {
        ui.label(RichText::new(e).color(theme::RED_TEXT).font(theme::font(12.0, Weight::Regular)));
    }
    ui.add_space(px(10.0));
    theme::hairline(ui);
    ui.add_space(px(10.0));

    let watchers: Vec<(String, WatchView)> = lock(&app.engine.watchers).iter().map(|w| (w.channel.clone(), lock(&w.phase).clone())).collect();
    let recording: Vec<String> = lock(&app.engine.slots).iter().filter(|s| s.state.is_active()).map(|s| s.channel.clone()).collect();
    let watch_h = if watchers.is_empty() { 0.0 } else { px(40.0) + px(34.0) * watchers.len() as f32 };

    egui::ScrollArea::vertical().id_salt("channel-list").max_height((ui.available_height() - watch_h).max(px(120.0))).show(ui, |ui| {
        if channels.is_empty() {
            ui.add_space(px(8.0));
            ui.label(RichText::new("No channels yet. Add one above; its live status is checked every minute.").color(theme::MUTED));
        }
        for c in &channels {
            let watching = watchers.iter().any(|(n, _)| *n == c.name);
            let is_recording = recording.contains(&c.name);
            channel_row(app, ui, c, watching, is_recording);
        }
    });

    if !watchers.is_empty() {
        ui.add_space(px(8.0));
        theme::hairline(ui);
        ui.add_space(px(10.0));
        theme::section_header(ui, "Watching", Some((&watchers.len().to_string(), theme::CYAN)));
        ui.add_space(px(4.0));
        for (name, view) in watchers {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(px(10.0), px(16.0)), Sense::hover());
                let (color, text) = match &view {
                    WatchView::Checking => (theme::CYAN, "checking...".to_owned()),
                    WatchView::Waiting { next_check, note } => {
                        let secs = next_check.saturating_duration_since(Instant::now()).as_secs();
                        (theme::CYAN_DIM, format!("{note} · next check {secs}s"))
                    }
                    WatchView::Recording => (theme::RED, "recording".to_owned()),
                    WatchView::Stopped(why) => (theme::DIM, format!("stopped: {why}")),
                };
                theme::dot(ui.painter(), r.center(), color, 3.0);
                ui.label(RichText::new(&name).font(theme::font(13.0, Weight::SemiBold)));
                ui.label(RichText::new(text).font(theme::mono(11.0)).color(theme::MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::icon_button(ui, Icon::Close, &format!("Stop watching {name}"), theme::MUTED).clicked() {
                        app.engine.stop_watch(&name);
                    }
                });
            });
        }
    }
}

fn channel_row(app: &mut App, ui: &mut Ui, c: &crate::engine::ChannelEntry, watching: bool, recording: bool) {
    let selected = app.channels.selected.as_deref() == Some(c.name.as_str());
    let stale = c.checked_at.is_none_or(|t| t.elapsed() > STALE_AFTER);
    let (dot, status): (Color32, String) = match &c.status {
        ChannelStatus::Live { .. } if recording => (theme::RED, "recording".into()),
        ChannelStatus::Live { .. } => (theme::GREEN, "live".into()),
        ChannelStatus::Offline => (theme::DIM, "offline".into()),
        ChannelStatus::Checking => (theme::CYAN_DIM, "checking".into()),
        ChannelStatus::Unknown => (theme::DIM, "unknown".into()),
        ChannelStatus::NotFound => (theme::AMBER, "not found".into()),
        ChannelStatus::Error(_) => (theme::AMBER, "check failed".into()),
    };
    let subtitle = match &c.status {
        ChannelStatus::Live { title, category, .. } => {
            [title.clone(), category.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · ")
        }
        ChannelStatus::Error(e) => e.clone(),
        _ => String::new(),
    };

    let width = ui.available_width();
    let height = if subtitle.is_empty() { px(40.0) } else { px(54.0) };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let p = ui.painter_at(rect);
    let fill = if selected {
        theme::TINT_CYAN
    } else if resp.hovered() {
        theme::ELEV
    } else {
        Color32::TRANSPARENT
    };
    p.rect(rect, CornerRadius::same(6), fill, Stroke::new(1.0, if selected { theme::CYAN_DIM } else { Color32::TRANSPARENT }), StrokeKind::Inside);
    let y = rect.top() + px(14.0);
    theme::dot(&p, egui::pos2(rect.left() + px(12.0), y + px(6.0)), dot, 3.5);
    p.text(egui::pos2(rect.left() + px(24.0), y), egui::Align2::LEFT_TOP, &c.name, theme::font(13.5, Weight::SemiBold), theme::TEXT);
    let status_text = if stale && c.checked_at.is_some() && !matches!(c.status, ChannelStatus::Checking) { format!("{status} · stale") } else { status };
    let mut right = rect.right() - px(10.0);
    if watching {
        let r = egui::Rect::from_center_size(egui::pos2(right - px(7.0), y + px(7.0)), vec2(px(14.0), px(14.0)));
        theme::paint_icon(&p, r, Icon::Eye, theme::CYAN);
        right -= px(22.0);
    }
    p.text(egui::pos2(right, y + px(1.0)), egui::Align2::RIGHT_TOP, status_text, theme::mono(11.0), if dot == theme::DIM { theme::MUTED } else { dot });
    if !subtitle.is_empty() {
        let galley = p.layout(subtitle.clone(), theme::font(11.5, Weight::Regular), theme::MUTED, width - px(36.0));
        let first_line: String = galley.rows.first().map(|r| r.text()).unwrap_or_default();
        let truncated = if galley.rows.len() > 1 { format!("{}…", first_line.trim_end()) } else { first_line };
        p.text(egui::pos2(rect.left() + px(24.0), y + px(20.0)), egui::Align2::LEFT_TOP, truncated, theme::font(11.5, Weight::Regular), theme::MUTED);
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(if subtitle.is_empty() { "Right-click for actions".to_owned() } else { subtitle });
    if resp.clicked() {
        app.channels.selected = Some(c.name.clone());
    }
    if resp.double_clicked() && c.status.is_live() && !recording {
        app.dialogs.open_record(&app.engine, &c.name, false);
    }
    let name = c.name.clone();
    let live = c.status.is_live();
    resp.context_menu(|ui| {
        ui.set_min_width(px(190.0));
        if ui.add_enabled(live && !recording, egui::Button::new("Record…")).on_disabled_hover_text(if recording { "Already recording" } else { "The channel is not live" }).clicked() {
            app.dialogs.open_record(&app.engine, &name, false);
            ui.close();
        }
        if watching {
            if ui.button("Stop watching").clicked() {
                app.engine.stop_watch(&name);
                ui.close();
            }
        } else if ui.button("Watch…").clicked() {
            app.dialogs.open_record(&app.engine, &name, true);
            ui.close();
        }
        ui.separator();
        if ui.button("Check now").clicked() {
            app.engine.check_channel(&name);
            ui.close();
        }
        if ui.button("Open on Kick").clicked() {
            crate::engine::open_with_system(&format!("https://kick.com/{name}"));
            ui.close();
        }
        ui.separator();
        if ui.button(RichText::new("Remove").color(theme::RED_TEXT)).clicked() {
            app.engine.remove_channel(&name);
            ui.close();
        }
    });
    ui.add_space(px(2.0));
}
