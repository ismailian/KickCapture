//! The CHAT pane: live chat from every live channel, one line per message:
//! `[channel] [user] [content]`.

use eframe::egui::{self, Color32, RichText, Ui};

use crate::{
    app::App,
    engine::{chat::ChatMessage, lock},
    theme::{self, Weight, px},
};

/// Lines drawn at most (the buffer keeps more).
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

/// A steady colour per user name.
fn user_color(name: &str) -> Color32 {
    const PALETTE: [Color32; 7] = [theme::CYAN_LIT, theme::AMBER, theme::GREEN, theme::PURPLE, theme::RED_TEXT, theme::TEXT, Color32::from_rgb(0x7F, 0xB8, 0xFF)];
    let h = name.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    PALETTE[(h as usize) % PALETTE.len()]
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let enabled = app.engine.chat_enabled.load(std::sync::atomic::Ordering::Relaxed);
    let (following, connected, total) = {
        let st = lock(&app.engine.chat);
        (st.following(), st.connected.len(), st.total)
    };
    ui.horizontal(|ui| {
        theme::section_label(ui, "Chat");
        theme::tag(ui, &format!("{connected}/{} live", following.len()), if connected > 0 { theme::CYAN } else { theme::DIM });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let label = if enabled { "Stop" } else { "Follow" };
            if theme::ghost_button(ui, label).on_hover_text("Follow the chat of every live channel in the list").clicked() {
                app.engine.set_chat_enabled(!enabled);
            }
            let pause = if app.chat.paused { "Resume" } else { "Pause" };
            if theme::ghost_button(ui, pause).on_hover_text("Freeze the view; messages keep arriving").clicked() {
                app.chat.paused = !app.chat.paused;
                app.chat.frozen.clear();
            }
            if theme::ghost_button(ui, "Clear").clicked() {
                app.engine.clear_chat();
                app.chat.frozen.clear();
            }
        });
    });
    ui.horizontal_wrapped(|ui| {
        if theme::chip(ui, "All", app.chat.channel.is_none()).clicked() {
            app.chat.channel = None;
        }
        for c in &following {
            if theme::chip(ui, c, app.chat.channel.as_deref() == Some(c.as_str())).clicked() {
                app.chat.channel = Some(c.clone());
            }
        }
        ui.add(egui::TextEdit::singleline(&mut app.chat.filter).hint_text("filter").desired_width(px(120.0)).font(theme::mono(11.5)));
    });
    ui.add_space(px(2.0));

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
                "Waiting for messages..."
            };
            ui.label(RichText::new(msg).color(theme::DIM));
        }
        let ch_w = px(84.0);
        let user_w = px(112.0);
        for m in &lines {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = px(8.0);
                ui.add_sized([ch_w, px(16.0)], egui::Label::new(theme::m(m.channel.clone(), 11.0, theme::CYAN_DIM)).truncate())
                    .on_hover_text(format!("{} · {}", m.channel, m.at.format("%H:%M:%S")));
                ui.add_sized([user_w, px(16.0)], egui::Label::new(RichText::new(&m.user).font(theme::font(12.0, Weight::Bold)).color(user_color(&m.user))).truncate());
                ui.add(egui::Label::new(RichText::new(&m.text).font(theme::font(12.0, Weight::Regular)).color(theme::TEXT_2)).wrap());
            });
        }
    });
    let _ = total;
}
