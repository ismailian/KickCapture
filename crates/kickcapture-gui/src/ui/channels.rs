//! Left pane: channels (add, live status, record, watch) and watchers.

use std::time::Instant;

use eframe::egui::{self, Align, Align2, Color32, CornerRadius, Layout, Pos2, RichText, Sense, Ui, vec2};

use crate::{
    app::App,
    engine::{ChannelEntry, ChannelStatus, channels::STALE_AFTER, lock, slots::WatchView},
    theme::{self, Icon, Weight, pad, px},
};

#[derive(Debug, Default)]
pub struct ChannelsUi {
    pub input: String,
    pub error: Option<String>,
    pub selected: Option<String>,
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let channels = lock(&app.engine.channels).clone();
    let watchers: Vec<(String, WatchView)> = lock(&app.engine.watchers).iter().map(|w| (w.channel.clone(), lock(&w.phase).clone())).collect();
    let recording: Vec<String> = lock(&app.engine.slots).iter().filter(|s| s.state.is_active()).map(|s| s.channel.clone()).collect();

    theme::pane_header(ui, "Channels", |ui| {
        if theme::icon_button(ui, Icon::Refresh, "Check every channel now", theme::MUTED).clicked() {
            app.engine.check_all();
        }
        ui.label(theme::note(format!("checked every {} s", crate::engine::channels::POLL_EVERY.as_secs())));
    });

    // Add: `> channel name` + Add.
    ui.add_space(px(10.0));
    theme::row(ui, px(32.0), |ui| {
        let w = ui.available_width() - px(66.0);
        let resp = ui.add_sized(
            [w, px(32.0)],
            egui::TextEdit::singleline(&mut app.channels.input)
                .hint_text(RichText::new("channel name or kick.com URL").color(theme::DIM))
                .font(theme::font(14.0, Weight::Regular))
                .margin(vec2(px(8.0), px(6.0)))
                .align(Align2::LEFT_CENTER),
        );
        let submit = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let add = ui.add_sized(
            [px(58.0), px(32.0)],
            egui::Button::new(RichText::new("Add").font(theme::font(14.0, Weight::SemiBold)).color(theme::ON_ACCENT)).fill(theme::CYAN).corner_radius(theme::RADIUS),
        );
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
    });
    if let Some(e) = app.channels.error.clone() {
        theme::row(ui, px(22.0), |ui| ui.label(RichText::new(e).font(theme::font(12.5, Weight::Regular)).color(theme::RED_TEXT)));
    }
    ui.add_space(px(10.0));
    theme::hairline(ui);

    egui::ScrollArea::vertical().id_salt("channels").auto_shrink([false, false]).show(ui, |ui| {
        let live: Vec<&ChannelEntry> = channels.iter().filter(|c| c.status.is_live()).collect();
        let other: Vec<&ChannelEntry> = channels.iter().filter(|c| !c.status.is_live()).collect();

        if theme::group(ui, "live", Some(Icon::Bolt), "Live", true, |ui| {
            theme::tag(ui, &live.len().to_string(), if live.is_empty() { theme::DIM } else { theme::GREEN });
        }) {
            if live.is_empty() {
                theme::note_row(ui, "No channel is live right now.");
            }
            for c in live {
                channel_row(app, ui, c, watchers.iter().any(|(n, _)| *n == c.name), recording.contains(&c.name));
            }
        }
        theme::group_end(ui);

        if theme::group(ui, "offline", Some(Icon::Users), "Offline", true, |ui| {
            theme::tag(ui, &other.len().to_string(), theme::MUTED);
        }) {
            if channels.is_empty() {
                theme::note_row(ui, "Add a channel above; its live status is checked every minute.");
            }
            for c in other {
                channel_row(app, ui, c, watchers.iter().any(|(n, _)| *n == c.name), false);
            }
        }
        theme::group_end(ui);

        if theme::group(ui, "watching", Some(Icon::Eye), "Watching", true, |ui| {
            theme::tag(ui, &watchers.len().to_string(), if watchers.is_empty() { theme::DIM } else { theme::CYAN });
        }) {
            if watchers.is_empty() {
                theme::note_row(ui, "Right-click a channel and pick Watch to record every broadcast.");
            }
            for (name, view) in &watchers {
                watcher_row(app, ui, name, view);
            }
        }
        theme::group_end(ui);
    });
}

/// A channel: dot, name (mono) and status; the stream title below when live.
fn channel_row(app: &mut App, ui: &mut Ui, c: &ChannelEntry, watching: bool, recording: bool) {
    let selected = app.channels.selected.as_deref() == Some(c.name.as_str());
    let stale = c.checked_at.is_some_and(|t| t.elapsed() > STALE_AFTER) && !matches!(c.status, ChannelStatus::Checking);
    let (dot, status): (Color32, String) = match &c.status {
        ChannelStatus::Live { .. } if recording => (theme::RED, "recording".into()),
        ChannelStatus::Live { .. } => (theme::GREEN, "live".into()),
        ChannelStatus::Offline => (theme::DIM, "offline".into()),
        ChannelStatus::Checking => (theme::CYAN_DIM, "checking".into()),
        ChannelStatus::Unknown => (theme::DIM, "unknown".into()),
        ChannelStatus::NotFound => (theme::AMBER, "not found".into()),
        ChannelStatus::Error(_) => (theme::AMBER, "check failed".into()),
    };
    let status = if stale { format!("{status} · stale") } else { status };
    let subtitle = match &c.status {
        ChannelStatus::Live { title, category, .. } => [title.clone(), category.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · "),
        ChannelStatus::Error(e) => e.clone(),
        _ => String::new(),
    };
    let h = if subtitle.is_empty() { px(32.0) } else { px(46.0) };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    let p = ui.painter_at(rect);
    let bg = if selected { theme::TINT_CYAN } else if resp.hovered() { theme::ELEV } else { Color32::TRANSPARENT };
    p.rect_filled(rect.shrink2(vec2(px(6.0), 1.0)), CornerRadius::same(4), bg);
    let x0 = rect.left() + pad();
    let line1 = if subtitle.is_empty() { rect.center().y } else { rect.top() + px(15.0) };
    theme::dot(&p, Pos2::new(x0 + px(4.0), line1), dot, 4.0);
    p.text(Pos2::new(x0 + px(16.0), line1), Align2::LEFT_CENTER, &c.name, theme::mono(14.0), theme::TEXT);
    let mut right = rect.right() - pad();
    if watching {
        theme::paint_icon(&p, egui::Rect::from_center_size(Pos2::new(right - px(7.0), line1), vec2(px(14.0), px(14.0))), Icon::Eye, theme::CYAN);
        right -= px(22.0);
    }
    let status_color = if dot == theme::DIM { theme::MUTED } else { dot };
    p.text(Pos2::new(right, line1), Align2::RIGHT_CENTER, status, theme::font(12.5, Weight::Regular), status_color);
    if !subtitle.is_empty() {
        let max_w = rect.width() - pad() * 2.0 - px(16.0);
        let g = p.layout(subtitle.clone(), theme::font(12.5, Weight::Regular), theme::MUTED, max_w);
        let first: String = g.rows.first().map(|r| r.text()).unwrap_or_default();
        let more = if g.rows.len() > 1 { "…" } else { "" };
        p.text(Pos2::new(x0 + px(16.0), rect.top() + px(32.0)), Align2::LEFT_CENTER, format!("{}{more}", first.trim_end()), theme::font(12.5, Weight::Regular), theme::MUTED);
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(if subtitle.is_empty() { "Right-click for actions".to_owned() } else { subtitle });
    if resp.clicked() {
        app.channels.selected = Some(c.name.clone());
    }
    let live = c.status.is_live();
    if resp.double_clicked() && live && !recording {
        app.dialogs.open_record(&app.engine, &c.name, false);
    }
    let name = c.name.clone();
    resp.context_menu(|ui| {
        ui.set_min_width(px(190.0));
        if ui
            .add_enabled(live && !recording, egui::Button::new("Record…"))
            .on_disabled_hover_text(if recording { "Already recording" } else { "The channel is not live" })
            .clicked()
        {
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
}

fn watcher_row(app: &mut App, ui: &mut Ui, name: &str, view: &WatchView) {
    let (color, text) = match view {
        WatchView::Checking => (theme::CYAN, "checking…".to_owned()),
        WatchView::Waiting { next_check, note } => {
            let secs = next_check.saturating_duration_since(Instant::now()).as_secs();
            (theme::CYAN_DIM, format!("{note} · next check in {secs}s"))
        }
        WatchView::Recording => (theme::RED, "recording".to_owned()),
        WatchView::Stopped(why) => (theme::DIM, format!("stopped: {why}")),
    };
    theme::row(ui, px(46.0), |ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = px(2.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(px(10.0), px(10.0)), Sense::hover());
                theme::dot(ui.painter(), r.center(), color, 4.0);
                ui.label(theme::m(name, 14.0, theme::TEXT));
            });
            ui.horizontal(|ui| {
                ui.add_space(px(18.0));
                ui.add(egui::Label::new(theme::note(text)).truncate());
            });
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if theme::icon_button(ui, Icon::Close, &format!("Stop watching {name}"), theme::MUTED).clicked() {
                app.engine.stop_watch(name);
            }
        });
    });
}
