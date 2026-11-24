//! The CHAT pane: live chat from every live channel, one row per message:
//! `[channel] [user] [content]`.

use eframe::egui::{self, Align, Color32, Layout, RichText, Ui};

use crate::{
    app::App,
    engine::{chat::ChatMessage, lock},
    theme::{self, Icon, Weight, px},
};

/// Rows drawn at most (the buffer keeps more).
const SHOWN: usize = 400;

#[derive(Debug, Default)]
pub struct ChatUi {
    /// Only this channel (None: all).
    pub channel: Option<String>,
    pub filter: String,
    /// Freeze the view (messages keep arriving).
    pub paused: bool,
    frozen: Vec<ChatMessage>,
}

const PALETTE: [Color32; 7] = [theme::CYAN_LIT, theme::AMBER, theme::GREEN, theme::PURPLE, theme::RED_TEXT, theme::BLUE, theme::TEXT];

/// A steady colour per name.
fn color_of(name: &str) -> Color32 {
    let h = name.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    PALETTE[(h as usize) % PALETTE.len()]
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let enabled = app.engine.chat_enabled.load(std::sync::atomic::Ordering::Relaxed);
    let (following, connected) = {
        let st = lock(&app.engine.chat);
        (st.following(), st.connected.len())
    };
    // The same tab strip as the pane next to it, so both line up.
    theme::strip(ui, |ui| {
        let badge = Some((format!("{connected} live"), if connected > 0 { theme::CYAN } else { theme::MUTED }));
        theme::tabs(ui, &[theme::Tab { icon: Some(Icon::Chat), label: "Chat", badge }], 0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(px(10.0));
            if theme::small_button(ui, if enabled { "Stop" } else { "Follow" }).on_hover_text("Follow the chat of every live channel in the list").clicked() {
                app.engine.set_chat_enabled(!enabled);
            }
            if theme::small_button(ui, if app.chat.paused { "Resume" } else { "Pause" }).on_hover_text("Freeze the view; messages keep arriving").clicked() {
                app.chat.paused = !app.chat.paused;
                app.chat.frozen.clear();
            }
            if theme::small_button(ui, "Clear").clicked() {
                app.engine.clear_chat();
                app.chat.frozen.clear();
            }
        });
    });
    // Channel picker (one chip, any number of channels) and the filter,
    // on the same row as the chips of the pane next to it.
    super::bottom::chips_row(ui, |ui| {
        let label = match &app.chat.channel {
            Some(c) => format!("{c} \u{25BE}"),
            None => format!("all channels \u{00B7} {} \u{25BE}", following.len()),
        };
        let dot = app.chat.channel.as_deref().map(color_of);
        let resp = theme::chip_dot(ui, &label, app.chat.channel.is_some(), dot, None).on_hover_text("Show one channel");
        egui::Popup::menu(&resp).show(|ui| {
            ui.set_min_width(px(180.0));
            if ui.selectable_label(app.chat.channel.is_none(), "all channels").clicked() {
                app.chat.channel = None;
                ui.close();
            }
            for c in &following {
                let text = RichText::new(c).font(theme::mono(12.5)).color(color_of(c));
                if ui.selectable_label(app.chat.channel.as_deref() == Some(c.as_str()), text).clicked() {
                    app.chat.channel = Some(c.clone());
                    ui.close();
                }
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(egui::TextEdit::singleline(&mut app.chat.filter).hint_text("filter user or text").desired_width(px(170.0)).font(theme::mono(12.5)));
        });
    });

    let filter = app.chat.filter.to_lowercase();
    let wanted = |m: &&ChatMessage| {
        app.chat.channel.as_ref().is_none_or(|c| &m.channel == c)
            && (filter.is_empty() || m.text.to_lowercase().contains(&filter) || m.user.to_lowercase().contains(&filter))
    };
    let lines: Vec<ChatMessage> = if app.chat.paused && !app.chat.frozen.is_empty() {
        app.chat.frozen.clone()
    } else {
        let st = lock(&app.engine.chat);
        let mut v: Vec<ChatMessage> = st.lines.iter().rev().filter(wanted).take(SHOWN).cloned().collect();
        v.reverse();
        v
    };
    if app.chat.paused && app.chat.frozen.is_empty() {
        app.chat.frozen = lines.clone();
    }

    egui::ScrollArea::vertical().id_salt("chat").auto_shrink([false, false]).stick_to_bottom(!app.chat.paused).show(ui, |ui| {
        if lines.is_empty() {
            let msg = if !enabled {
                "Chat is off. Press Follow to see the chat of live channels."
            } else if following.is_empty() {
                "No channel is live. Chats appear here as channels go live."
            } else {
                "Waiting for messages…"
            };
            theme::note_row(ui, msg);
        }
        let ch_w = px(92.0);
        let user_w = px(120.0);
        for m in &lines {
            theme::row(ui, px(22.0), |ui| {
                ui.spacing_mut().item_spacing.x = px(12.0);
                theme::cell(ui, ch_w, theme::m(m.channel.clone(), 12.5, color_of(&m.channel))).on_hover_text(format!("{} · {}", m.channel, m.at.format("%H:%M:%S")));
                theme::cell(ui, user_w, RichText::new(&m.user).font(theme::font(13.0, Weight::SemiBold)).color(color_of(&m.user)));
                ui.add(egui::Label::new(RichText::new(&m.text).font(theme::font(13.0, Weight::Regular)).color(theme::TEXT_2)).truncate())
                    .on_hover_text(&m.text);
            });
        }
    });
}
