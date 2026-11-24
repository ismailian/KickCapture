//! The clip studio: watch each clip (with sound), read the model's notes,
//! keep or discard it, edit its title, render it, publish it (only when you
//! click Publish).

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, Key, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, vec2,
};
use kickcapture_clips::{CLIP_FILE, review::Decision};
use kickcapture_core::util::{format_hms, secs_f64};
use kickcapture_pipeline::render::{SHORT_FILE, WIDE_FILE};

use crate::{
    app::App,
    engine::{library::ClipEntry, lock, player::ClipPlayer},
    theme::{self, px, Icon, Weight},
};

#[derive(Default)]
pub struct StudioUi {
    pub recording: Option<PathBuf>,
    pub clip: Option<PathBuf>,
    pub player: Option<ClipPlayer>,
    texture: Option<TextureHandle>,
    /// Which file plays: `short`, `wide` or `raw`.
    pub source: String,
    edit_for: Option<PathBuf>,
    title: String,
    description: String,
    pub show: ShowFilter,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ShowFilter {
    #[default]
    All,
    Pending,
    Keep,
    Discard,
}

impl ShowFilter {
    const ALL: [Self; 4] = [Self::All, Self::Pending, Self::Keep, Self::Discard];

    fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Pending => "pending",
            Self::Keep => "keep",
            Self::Discard => "discard",
        }
    }

    fn color(self) -> Option<Color32> {
        match self {
            Self::All => None,
            Self::Pending => Some(decision_color(Decision::Pending)),
            Self::Keep => Some(decision_color(Decision::Keep)),
            Self::Discard => Some(decision_color(Decision::Discard)),
        }
    }

    fn matches(self, d: Decision) -> bool {
        match self {
            Self::All => true,
            Self::Pending => d == Decision::Pending,
            Self::Keep => d == Decision::Keep,
            Self::Discard => d == Decision::Discard,
        }
    }
}

impl std::fmt::Debug for StudioUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioUi").field("recording", &self.recording).field("clip", &self.clip).finish()
    }
}

impl StudioUi {
    pub fn open(&mut self, dir: PathBuf) {
        if self.recording.as_ref() != Some(&dir) {
            self.recording = Some(dir);
            self.clip = None;
            self.player = None;
            self.edit_for = None;
        }
    }
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let entries = lock(&app.engine.library).entries.clone();
    let with_clips: Vec<_> = entries.iter().filter(|e| !e.clips.is_empty()).collect();
    if app.studio.recording.is_none()
        && let Some(sel) = app.library.selected.clone().filter(|d| with_clips.iter().any(|e| &e.dir == d))
    {
        app.studio.open(sel);
    }
    let Some(entry) = app.studio.recording.clone().and_then(|d| entries.iter().find(|e| e.dir == d).cloned()) else {
        ui.add_space(px(40.0));
        ui.vertical_centered(|ui| {
            ui.label(theme::spaced("clip studio", 12.0, theme::LABEL, Weight::Bold));
            ui.add_space(px(6.0));
            ui.label(RichText::new("Pick a recording with clips in the library, or run Clip it on one.").color(theme::MUTED));
            ui.add_space(px(12.0));
            for e in with_clips.iter().take(8) {
                if theme::ghost_button(ui, &format!("{} · {} clips", crate::engine::jobs::short_name(&e.dir), e.clips.len())).clicked() {
                    app.studio.open(e.dir.clone());
                }
            }
        });
        return;
    };
    if app.studio.clip.as_ref().is_none_or(|c| !entry.clips.iter().any(|x| &x.dir == c)) {
        app.studio.clip = entry.clips.first().map(|c| c.dir.clone());
        app.studio.player = None;
    }
    keyboard(app, ui, &entry.clips);

    // Three fixed columns: clip list | player | notes and decision.
    let area = ui.available_rect_before_wrap();
    let gap = px(10.0);
    let list_w = px(260.0).min(area.width() * 0.25);
    let side_w = px(330.0).min(area.width() * 0.32);
    let list_rect = Rect::from_min_size(area.min, vec2(list_w, area.height()));
    let side_rect = Rect::from_min_max(Pos2::new(area.right() - side_w, area.top()), area.max);
    let player_rect = Rect::from_min_max(Pos2::new(list_rect.right() + gap, area.top()), Pos2::new(side_rect.left() - gap, area.bottom()));
    let column = |ui: &mut Ui, r: Rect| ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::top_down(egui::Align::Min)));
    let mut list_ui = column(ui, list_rect);
    list_ui.set_clip_rect(list_rect);
    clip_list(app, &mut list_ui, &entry);
    let current = app.studio.clip.clone().and_then(|d| entry.clips.iter().find(|x| x.dir == d).cloned());
    if let Some(c) = current {
        let mut player_ui = column(ui, player_rect);
        player_ui.set_clip_rect(player_rect);
        player(app, &mut player_ui, &c);
        let mut side_ui = column(ui, side_rect);
        side_ui.set_clip_rect(side_rect);
        egui::ScrollArea::vertical().id_salt("studio-side").auto_shrink([false, false]).show(&mut side_ui, |ui| side(app, ui, &c));
    }
    ui.allocate_rect(area, Sense::hover());
}

fn decision_color(d: Decision) -> Color32 {
    match d {
        Decision::Keep => theme::GREEN,
        Decision::Discard => theme::RED,
        Decision::Pending => theme::LINE_3,
    }
}

fn clip_list(app: &mut App, ui: &mut Ui, entry: &crate::engine::LibraryEntry) {
    theme::card_frame().show(ui, |ui| {
        ui.set_min_height(ui.available_height() - px(26.0));
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            theme::section_label(ui, "Clips");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(theme::m(format!("{} kept / {}", entry.kept(), entry.clips.len()), 11.0, theme::MUTED));
            });
        });
        // Recording name, and the filter as one dropdown on the same row.
        ui.horizontal(|ui| {
            let count = |f: ShowFilter| entry.clips.iter().filter(|c| f.matches(c.review.decision)).count();
            let cur = app.studio.show;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let resp = theme::chip_dot(ui, &format!("{} \u{00B7} {} \u{25BE}", cur.label(), count(cur)), cur != ShowFilter::All, cur.color(), None)
                    .on_hover_text("Show clips by decision");
                egui::Popup::menu(&resp).show(|ui| {
                    for f in ShowFilter::ALL {
                        let text = RichText::new(format!("{}  {}", f.label(), count(f))).font(theme::mono(12.5));
                        if ui.selectable_label(app.studio.show == f, text).clicked() {
                            app.studio.show = f;
                            ui.close();
                        }
                    }
                });
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(crate::engine::jobs::short_name(&entry.dir)).font(theme::font(12.5, Weight::SemiBold)).color(theme::TEXT_2)).truncate());
                });
            });
        });
        ui.add_space(px(4.0));
        let show = app.studio.show;
        egui::ScrollArea::vertical().id_salt("clip-list").auto_shrink([false, false]).show(ui, |ui| {
            for c in entry.clips.iter().filter(|c| show.matches(c.review.decision)) {
                let selected = app.studio.clip.as_ref() == Some(&c.dir);
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), px(62.0)), Sense::click());
                let p = ui.painter_at(rect);
                p.rect(rect, CornerRadius::same(6), if selected { theme::TINT_CYAN } else if resp.hovered() { theme::FIELD } else { Color32::TRANSPARENT }, Stroke::new(1.0, if selected { theme::CYAN_DIM } else { theme::LINE }), StrokeKind::Inside);
                p.rect_filled(Rect::from_min_size(rect.min, vec2(px(3.0), rect.height())), CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 }, decision_color(c.review.decision));
                let x = rect.left() + px(12.0);
                p.text(Pos2::new(x, rect.top() + px(8.0)), egui::Align2::LEFT_TOP, format!("#{:02}", c.info.index), theme::mono_bold(11.5), theme::TEXT_2);
                p.text(Pos2::new(x + px(38.0), rect.top() + px(8.0)), egui::Align2::LEFT_TOP, format!("{} · {:.0}s", format_hms(secs_f64(c.info.start)), c.info.duration), theme::mono(11.0), theme::MUTED);
                let badge = c.info.ai.as_ref().map(|a| (format!("{} {}/10", a.category, a.score), theme::AMBER)).unwrap_or_else(|| (format!("score {:.1}", c.info.score), theme::LABEL));
                p.text(Pos2::new(rect.right() - px(10.0), rect.top() + px(44.0)), egui::Align2::RIGHT_TOP, badge.0, theme::mono(10.0), badge.1);
                let title = c.review.title.clone().or_else(|| c.info.ai.as_ref().map(|a| a.title.clone())).unwrap_or_else(|| c.info.reasons());
                let g = p.layout(title, theme::font(12.5, Weight::SemiBold), theme::TEXT, rect.width() - px(22.0));
                let first: String = g.rows.first().map(|r| r.text()).unwrap_or_default();
                let more = if g.rows.len() > 1 { "…" } else { "" };
                p.text(Pos2::new(x, rect.top() + px(26.0)), egui::Align2::LEFT_TOP, format!("{}{more}", first.trim_end()), theme::font(12.5, Weight::SemiBold), theme::TEXT);
                let mut tags = Vec::new();
                if c.short {
                    tags.push("SHORT");
                }
                if c.transcript.is_some() {
                    tags.push("TEXT");
                }
                if !c.published.is_empty() {
                    tags.push("ON YOUTUBE");
                }
                p.text(Pos2::new(x, rect.top() + px(44.0)), egui::Align2::LEFT_TOP, tags.join(" · "), theme::mono(9.5), theme::CYAN_DIM);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    select(app, &c.dir);
                }
                ui.add_space(px(4.0));
            }
        });
    });
}

fn select(app: &mut App, clip: &Path) {
    if app.studio.clip.as_deref() != Some(clip) {
        app.studio.clip = Some(clip.to_path_buf());
        app.studio.player = None;
        app.studio.texture = None;
    }
}

/// The file to play for the chosen source.
fn play_file(c: &ClipEntry, source: &str) -> (PathBuf, bool) {
    match source {
        "short" if c.short => (c.dir.join(SHORT_FILE), true),
        "wide" if c.wide => (c.dir.join(WIDE_FILE), false),
        "raw" => (c.dir.join(CLIP_FILE), false),
        _ if c.short => (c.dir.join(SHORT_FILE), true),
        _ if c.wide => (c.dir.join(WIDE_FILE), false),
        _ => (c.dir.join(CLIP_FILE), false),
    }
}

fn player(app: &mut App, ui: &mut Ui, c: &ClipEntry) {
    let (file, vertical) = play_file(c, &app.studio.source);
    if app.studio.player.as_ref().is_none_or(|p| p.file != file) {
        let ffmpeg = app.engine.settings().render.ffmpeg.clone().or_else(crate::assets::bundled_ffmpeg).unwrap_or_else(|| "ffmpeg".into());
        app.studio.player = Some(ClipPlayer::new(ffmpeg, &file, c.info.duration, vertical));
        app.studio.texture = None;
    }
    theme::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            theme::section_label(ui, "Preview");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (s, label, ok) in [("raw", "clip.ts", true), ("wide", "16:9", c.wide), ("short", "9:16 Short", c.short)] {
                    let on = app.studio.source == s || (app.studio.source.is_empty() && file.ends_with(match s {
                        "short" => SHORT_FILE,
                        "wide" => WIDE_FILE,
                        _ => CLIP_FILE,
                    }));
                    if ok && theme::chip(ui, label, on).clicked() {
                        app.studio.source = s.into();
                    }
                }
            });
        });
        ui.add_space(px(6.0));
        let Some(p) = app.studio.player.as_mut() else { return };
        p.tick();
        if p.fresh
            && let Some(f) = &p.current
        {
            let img = ColorImage::from_rgba_unmultiplied([p.size.0, p.size.1], &f.rgba);
            match &mut app.studio.texture {
                Some(t) => t.set(img, TextureOptions::LINEAR),
                None => app.studio.texture = Some(ui.ctx().load_texture("clip-player", img, TextureOptions::LINEAR)),
            }
            p.fresh = false;
        }
        let aspect = p.size.0 as f32 / p.size.1 as f32;
        let max_h = (ui.available_height() - px(70.0)).max(px(160.0));
        let w = ui.available_width().min(max_h * aspect);
        let h = w / aspect;
        let (frame_rect, frame_resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
        let video = Rect::from_center_size(frame_rect.center(), vec2(w, h));
        let painter = ui.painter();
        painter.rect_filled(frame_rect, CornerRadius::same(6), Color32::BLACK);
        match &app.studio.texture {
            Some(t) => {
                painter.image(t.id(), video, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            }
            None => {
                let msg = lock(&p.error).clone().unwrap_or_else(|| "Press play (Space)".into());
                theme::centered_text(painter, video, &msg, theme::mono(12.0), theme::DIM);
            }
        }
        let playing = p.is_playing();
        if frame_resp.clicked() {
            let playing_now = p.is_playing();
            if playing_now {
                p.pause();
            } else {
                let audio = app.audio.get_or_insert_with(crate::engine::player::AudioOut::open).as_ref();
                p.toggle(audio);
            }
        }
        ui.add_space(px(6.0));
        let p = app.studio.player.as_mut().expect("player");
        ui.horizontal(|ui| {
            let (icon, tip) = if playing { (Icon::Pause, "Pause (Space)") } else { (Icon::Play, "Play (Space)") };
            if theme::icon_button(ui, icon, tip, theme::CYAN).clicked() {
                let audio = app.audio.get_or_insert_with(crate::engine::player::AudioOut::open).as_ref();
                p.toggle(audio);
            }
            let pos = p.position();
            ui.label(theme::m(format!("{} / {}", format_hms(secs_f64(pos)), format_hms(secs_f64(p.duration))), 12.0, theme::TEXT_2));
            // Seek bar.
            let (bar, resp) = ui.allocate_exact_size(vec2(ui.available_width(), px(18.0)), Sense::click_and_drag());
            let track = Rect::from_center_size(bar.center(), vec2(bar.width(), px(4.0)));
            ui.painter().rect_filled(track, CornerRadius::same(2), theme::LINE_2);
            let frac = (pos / p.duration.max(0.1)) as f32;
            let mut fill = track;
            fill.set_width(track.width() * frac.clamp(0.0, 1.0));
            ui.painter().rect_filled(fill, CornerRadius::same(2), theme::CYAN);
            ui.painter().circle_filled(Pos2::new(track.left() + track.width() * frac.clamp(0.0, 1.0), track.center().y), 5.0, theme::CYAN_LIT);
            if (resp.clicked() || resp.drag_stopped())
                && let Some(at) = resp.interact_pointer_pos()
            {
                let t = ((at.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * p.duration;
                let audio = app.audio.get_or_insert_with(crate::engine::player::AudioOut::open).as_ref();
                p.play_from(t, audio);
            }
        });
        if playing {
            ui.ctx().request_repaint();
        }
    });
}

fn side(app: &mut App, ui: &mut Ui, c: &ClipEntry) {
    if app.studio.edit_for.as_ref() != Some(&c.dir) {
        app.studio.edit_for = Some(c.dir.clone());
        app.studio.title = c.review.title.clone().unwrap_or_default();
        app.studio.description = c.review.description.clone().unwrap_or_default();
    }
    let suggested = c.info.ai.as_ref().map(|a| a.title.clone()).unwrap_or_else(|| format!("{} (clip {:02})", c.info.title.clone().unwrap_or_else(|| "Livestream".into()), c.info.index));

    theme::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_header(ui, "Your decision", Some((c.review.decision.as_str(), decision_color(c.review.decision))));
        ui.add_space(px(4.0));
        ui.horizontal(|ui| {
            for (d, label, key, color) in [(Decision::Keep, "Keep", "A", theme::GREEN), (Decision::Discard, "Discard", "X", theme::RED), (Decision::Pending, "Undecided", "U", theme::MUTED)] {
                let on = c.review.decision == d;
                let b = egui::Button::new(RichText::new(format!("{label}  {key}")).font(theme::font(12.0, Weight::Bold)).color(if on { theme::ON_ACCENT } else { color }))
                    .fill(if on { color } else { theme::FIELD })
                    .stroke(Stroke::new(1.0, color.gamma_multiply(0.7)))
                    .corner_radius(theme::RADIUS);
                if ui.add(b).clicked() {
                    save_review(app, c, d);
                }
            }
        });
        ui.add_space(px(8.0));
        ui.horizontal(|ui| {
            ui.label(RichText::new("YouTube title").font(theme::font(12.0, Weight::SemiBold)).color(theme::TEXT_2));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let n = if app.studio.title.is_empty() { suggested.chars().count() } else { app.studio.title.chars().count() };
                ui.label(theme::m(format!("{n}/100"), 11.0, if n > 100 { theme::RED_TEXT } else { theme::MUTED }));
            });
        });
        ui.add(egui::TextEdit::singleline(&mut app.studio.title).hint_text(&suggested).desired_width(f32::INFINITY).char_limit(100));
        ui.label(RichText::new("Description").font(theme::font(12.0, Weight::SemiBold)).color(theme::TEXT_2));
        ui.add(egui::TextEdit::multiline(&mut app.studio.description).hint_text("empty: the template, with the model's summary").desired_rows(3).desired_width(f32::INFINITY));
        ui.horizontal(|ui| {
            if theme::ghost_button(ui, "Save texts").clicked() {
                save_review(app, c, c.review.decision);
            }
            if theme::icon_text_button(ui, Icon::Film, "Render this", theme::TEXT).clicked() {
                app.dialogs.open_render(&c.dir, false);
            }
        });
        ui.add_space(px(6.0));
        let yt = lock(&app.engine.youtube).clone();
        let label = if c.published.is_empty() { "Publish…" } else { "Publish again…" };
        let r = ui.add_sized([ui.available_width(), px(34.0)], egui::Button::new(theme::spaced(label, 12.0, theme::ON_ACCENT, Weight::Bold)).fill(theme::CYAN).corner_radius(theme::RADIUS));
        let r = r.on_hover_text(if yt.signed_in { "Upload to YouTube (you choose the visibility)" } else { "Sign in to YouTube in Settings first" });
        if r.clicked() {
            let title = if app.studio.title.trim().is_empty() { suggested.clone() } else { app.studio.title.clone() };
            app.dialogs.open_publish(&c.dir, title, app.engine.settings().youtube.privacy);
        }
        for (file, url) in &c.published {
            ui.horizontal(|ui| {
                ui.label(theme::m(file.clone(), 11.5, theme::MUTED));
                ui.hyperlink_to(RichText::new(url).font(theme::mono(11.5)), url);
            });
        }
    });
    ui.add_space(px(8.0));

    if let Some(a) = &c.info.ai {
        theme::card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::section_header(ui, "The model's notes", Some((&format!("{} · {}/10", a.category, a.score), theme::AMBER)));
            if a.sensitive {
                theme::tag(ui, "sensitive: check before posting", theme::RED);
            }
            if !a.hook.is_empty() {
                ui.label(RichText::new(format!("Hook: {}", a.hook)).font(theme::font(12.5, Weight::SemiBold)));
            }
            ui.label(RichText::new(&a.summary).color(theme::TEXT_2));
            ui.label(RichText::new(&a.reason).color(theme::MUTED));
            if !a.quote.is_empty() {
                ui.label(RichText::new(format!("“{}”", a.quote)).italics().color(theme::CYAN_LIT));
            }
            if !a.tags.is_empty() {
                ui.label(theme::m(a.tags.iter().map(|t| format!("#{t}")).collect::<Vec<_>>().join(" "), 11.5, theme::CYAN_DIM));
            }
        });
        ui.add_space(px(8.0));
    }
    theme::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_label(ui, "Signals");
        theme::kv(ui, "Audio", theme::m(format!("+{:.0} dB over normal", c.info.loudness_above_baseline_db), 12.0, theme::TEXT));
        theme::kv(ui, "Chat", theme::m(format!("x{:.1} · {} msgs", c.info.chat_ratio, c.info.chat_messages), 12.0, theme::TEXT));
        theme::kv(ui, "Score", theme::m(format!("{:.1}", c.info.score), 12.0, theme::TEXT));
        if !c.info.chat_top.is_empty() {
            ui.label(theme::m(format!("chat: {}", c.info.chat_top.join(", ")), 11.5, theme::MUTED));
        }
    });
    ui.add_space(px(8.0));
    if theme::icon_text_button(ui, Icon::Folder, "Open the clip folder", theme::TEXT_2).clicked() {
        app.engine.open_path(&c.dir);
    }
}

fn save_review(app: &mut App, c: &ClipEntry, d: Decision) {
    let t = Some(app.studio.title.trim().to_owned()).filter(|s| !s.is_empty());
    let desc = Some(app.studio.description.trim().to_owned()).filter(|s| !s.is_empty());
    app.engine.set_review(&c.dir, d, t, desc);
    app.notify(format!("Clip {:02}: {}", c.info.index, d.as_str()), false);
}

/// A keep, X discard, U undecided, J/K next/previous, Space play/pause.
fn keyboard(app: &mut App, ui: &mut Ui, clips: &[ClipEntry]) {
    if ui.ctx().memory(|m| m.focused().is_some()) || ui.ctx().egui_wants_keyboard_input() {
        return;
    }
    let (a, x, u, j, k, space) = ui.input(|i| {
        (i.key_pressed(Key::A), i.key_pressed(Key::X), i.key_pressed(Key::U), i.key_pressed(Key::J) || i.key_pressed(Key::ArrowDown), i.key_pressed(Key::K) || i.key_pressed(Key::ArrowUp), i.key_pressed(Key::Space))
    });
    let idx = app.studio.clip.as_ref().and_then(|c| clips.iter().position(|x| &x.dir == c));
    let Some(i) = idx else { return };
    let c = &clips[i];
    if a {
        save_review(app, c, Decision::Keep);
    } else if x {
        save_review(app, c, Decision::Discard);
    } else if u {
        save_review(app, c, Decision::Pending);
    } else if j && i + 1 < clips.len() {
        select(app, &clips[i + 1].dir);
    } else if k && i > 0 {
        select(app, &clips[i - 1].dir);
    } else if space && let Some(p) = app.studio.player.as_mut() {
        let audio = app.audio.get_or_insert_with(crate::engine::player::AudioOut::open).as_ref();
        p.toggle(audio);
    }
}
