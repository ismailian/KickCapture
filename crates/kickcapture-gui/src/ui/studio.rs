//! The clip studio: watch each clip (with sound), read the model's notes,
//! keep or discard it, edit its title, render it, publish it (only when you
//! click Publish).

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, Key, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, vec2,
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
    was_focused: bool,
    close_anyway: bool,
    tab: SideTab,
}

/// The inspector's tabs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum SideTab {
    #[default]
    Decide,
    YouTube,
    Notes,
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

/// The studio app's whole window:
///
/// ```text
/// +--------------------------------------------------------------------------+
/// | [Studio]  recording v  · 12 clips · 3 kept        transcript folder gear |
/// +-------------+------------------------------------------+-----------------+
/// | CLIPS       |                                          | DECIDE YT NOTES |
/// | filter chips|            the player (fills)            | keep / discard  |
/// | #01 ...     |                                          | signals         |
/// | #02 ...     |  > 00:12 / 00:34  ------o-------------   | NOTES SIGNALS   |
/// +-------------+------------------------------------------+-----------------+
/// | RECORDING  [#01]   [#02] [#03]   |playhead     [#04]       (timeline)    |
/// | JOBS (this window's renders and uploads)                                 |
/// | status bar                                                               |
/// +--------------------------------------------------------------------------+
/// ```
pub fn window(app: &mut App, ui: &mut Ui) {
    confirm_close(app, ui.ctx());
    let focused = ui.ctx().input(|i| i.viewport().focused.unwrap_or(true));
    // Clips made by the capture app show up when you come back to the window.
    if focused && !app.studio.was_focused {
        app.engine.rescan_library();
    }
    app.studio.was_focused = focused;

    egui::Panel::bottom("statusbar").exact_size(px(28.0)).frame(theme::pane_frame(theme::BAR)).show(ui, |ui| super::statusbar::show(app, ui));
    egui::Panel::bottom("jobs-pane")
        .resizable(true)
        .default_size(px(120.0))
        .size_range(px(70.0)..=px(480.0))
        .frame(theme::pane_frame(theme::PANEL))
        .show(ui, |ui| super::bottom::jobs(app, ui));
    egui::Panel::top("studio-header").exact_size(theme::header_h()).frame(egui::Frame::new().fill(theme::TAB_BG)).show(ui, |ui| header(app, ui));

    let entries = lock(&app.engine.library).entries.clone();
    let entry = app.studio.recording.clone().and_then(|d| entries.iter().find(|e| e.dir == d).cloned());
    let Some(entry) = entry.filter(|e| !e.clips.is_empty()) else {
        egui::CentralPanel::no_frame().show(ui, |ui| {
            theme::paint_stage(ui.painter(), ui.max_rect());
            empty(app, ui, &entries);
        });
        return;
    };
    if app.studio.clip.as_ref().is_none_or(|c| !entry.clips.iter().any(|x| &x.dir == c)) {
        app.studio.clip = entry.clips.first().map(|c| c.dir.clone());
        app.studio.player = None;
    }
    keyboard(app, ui, &entry.clips);
    let current = app.studio.clip.clone().and_then(|d| entry.clips.iter().find(|x| x.dir == d).cloned());

    egui::Panel::bottom("studio-timeline").exact_size(px(84.0)).frame(theme::pane_frame(theme::PANEL)).show(ui, |ui| timeline(app, ui, &entry));
    egui::Panel::left("studio-clips")
        .resizable(true)
        .default_size(px(300.0))
        .size_range(px(240.0)..=px(460.0))
        .frame(theme::pane_frame(theme::PANEL))
        .show(ui, |ui| clip_list(app, ui, &entry));
    egui::Panel::right("studio-inspector")
        .resizable(true)
        .default_size(px(400.0))
        .size_range(px(330.0)..=px(560.0))
        .frame(theme::pane_frame(theme::PANEL_2))
        .show(ui, |ui| {
            if let Some(c) = &current {
                side_tabs(app, ui);
                egui::ScrollArea::vertical().id_salt("studio-side").auto_shrink([false, false]).show(ui, |ui| {
                    egui::Frame::new().inner_margin(Margin::same(px(12.0) as i8)).show(ui, |ui| side(app, ui, c));
                });
            }
        });
    egui::CentralPanel::no_frame().show(ui, |ui| {
        theme::paint_stage(ui.painter(), ui.max_rect());
        if let Some(c) = &current {
            egui::Frame::new().inner_margin(Margin::same(px(14.0) as i8)).show(ui, |ui| player(app, ui, c));
        }
    });
}

/// The header: which recording, its counts, and the window's actions.
fn header(app: &mut App, ui: &mut Ui) {
    let rect = ui.max_rect();
    theme::header_line(ui.painter(), rect);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(px(4.0), 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    let ui = &mut child;
    theme::tabs(ui, &[theme::Tab { icon: Some(Icon::Film), label: "Studio", badge: None }], 0);
    ui.add_space(px(12.0));
    let entries = lock(&app.engine.library).entries.clone();
    let current = app.studio.recording.as_ref().and_then(|d| entries.iter().find(|e| &e.dir == d));
    let name = current.map_or_else(|| "Pick a recording".to_owned(), |e| crate::engine::jobs::short_name(&e.dir));
    let resp = theme::chip(ui, &format!("{name}  \u{25BE}"), current.is_some()).on_hover_text("Recordings with clips");
    egui::Popup::menu(&resp).show(|ui| {
        egui::ScrollArea::vertical().max_height(px(420.0)).show(ui, |ui| {
            let mut any = false;
            for e in entries.iter().filter(|e| !e.clips.is_empty()) {
                any = true;
                let on = app.studio.recording.as_ref() == Some(&e.dir);
                let text = RichText::new(format!("{}   {} clips · {} kept", crate::engine::jobs::short_name(&e.dir), e.clips.len(), e.kept())).font(theme::mono(12.5));
                if ui.selectable_label(on, text).clicked() {
                    app.studio.open(e.dir.clone());
                    ui.close();
                }
            }
            if !any {
                ui.label(RichText::new("No recording has clips yet.").color(theme::MUTED));
            }
        });
    });
    if let Some(e) = current {
        ui.add_space(px(8.0));
        ui.label(theme::m(format!("{} clips · {} kept · {} rendered · {} on YouTube", e.clips.len(), e.kept(), e.rendered(), e.published()), 12.0, theme::MUTED));
    }
    let current = current.map(|e| (e.dir.clone(), e.has_transcript, e.kept()));
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.add_space(px(6.0));
        if theme::icon_button(ui, Icon::Gear, "Settings", theme::MUTED).clicked() {
            app.open_settings();
        }
        let Some((d, transcript, kept)) = current else { return };
        if theme::icon_button(ui, Icon::Folder, "Open the recording's folder", theme::MUTED).clicked() {
            app.engine.open_path(&d);
        }
        if transcript && theme::ghost_button(ui, "Transcript").clicked() {
            app.dialogs.open_transcript(&d);
        }
        if kept > 0 && theme::icon_text_button(ui, Icon::Scissors, "Render kept", theme::TEXT).on_hover_text("Render every kept clip").clicked() {
            app.dialogs.open_render(&d, true);
        }
    });
}

/// No recording chosen (or it has no clips): pick one.
fn empty(app: &mut App, ui: &mut Ui, entries: &[crate::engine::LibraryEntry]) {
    ui.add_space(px(60.0));
    ui.vertical_centered(|ui| {
        ui.label(theme::spaced("clip studio", 12.0, theme::LABEL, Weight::Bold));
        ui.add_space(px(6.0));
        let scanning = lock(&app.engine.library).scanning;
        let msg = if scanning { "Reading the recordings…" } else { "Pick a recording with clips. Clip it (in KickCapture) makes clips from a recording." };
        ui.label(RichText::new(msg).color(theme::MUTED));
        ui.add_space(px(14.0));
        for e in entries.iter().filter(|e| !e.clips.is_empty()).take(12) {
            if theme::ghost_button(ui, &format!("{} · {} clips · {} kept", crate::engine::jobs::short_name(&e.dir), e.clips.len(), e.kept())).clicked() {
                app.studio.open(e.dir.clone());
            }
        }
    });
}

/// Closing the studio cancels its renders and uploads: ask first.
fn confirm_close(app: &mut App, ctx: &egui::Context) {
    let running = lock(&app.engine.jobs).iter().filter(|j| j.is_running()).count();
    if running > 0 && ctx.input(|i| i.viewport().close_requested()) && !app.studio.close_anyway {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        app.confirm_close = true;
    }
    if !app.confirm_close {
        return;
    }
    let mut close = None;
    egui::Modal::new(egui::Id::unique("studio-close")).show(ctx, |ui| {
        ui.set_width(px(380.0));
        theme::section_label(ui, "Close the studio?");
        let (n, verb, them) = if running == 1 { ("1 job", "is", "it") } else { ("", "are", "them") };
        let n = if n.is_empty() { format!("{running} jobs") } else { n.to_owned() };
        ui.label(format!("{n} {verb} still running (renders or uploads). Closing cancels {them}."));
        ui.add_space(px(10.0));
        ui.horizontal(|ui| {
            if theme::danger_button(ui, "Close anyway").clicked() {
                close = Some(true);
            }
            if theme::ghost_button(ui, "Keep working").clicked() {
                close = Some(false);
            }
        });
    });
    match close {
        Some(true) => {
            app.confirm_close = false;
            app.studio.close_anyway = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        Some(false) => app.confirm_close = false,
        None => {}
    }
}

fn decision_color(d: Decision) -> Color32 {
    match d {
        Decision::Keep => theme::GREEN,
        Decision::Discard => theme::RED,
        Decision::Pending => theme::LINE_3,
    }
}

fn clip_list(app: &mut App, ui: &mut Ui, entry: &crate::engine::LibraryEntry) {
    theme::pane_header(ui, "Clips", |ui| {
        ui.add_space(px(12.0));
        ui.label(theme::m(format!("{} kept / {}", entry.kept(), entry.clips.len()), 11.5, theme::MUTED));
    });
    egui::Frame::new().inner_margin(Margin::same(px(10.0) as i8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        // The decision filter, one chip each, with counts.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = px(4.0);
            for f in ShowFilter::ALL {
                let n = entry.clips.iter().filter(|c| f.matches(c.review.decision)).count();
                if theme::chip_dot(ui, &format!("{} {n}", f.label()), app.studio.show == f, f.color(), None).clicked() {
                    app.studio.show = f;
                }
            }
        });
        ui.add_space(px(8.0));
        let show = app.studio.show;
        egui::ScrollArea::vertical().id_salt("clip-list").auto_shrink([false, false]).show(ui, |ui| {
            for c in entry.clips.iter().filter(|c| show.matches(c.review.decision)) {
                let selected = app.studio.clip.as_ref() == Some(&c.dir);
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), px(34.0)), Sense::click());
                let p = ui.painter_at(rect);
                p.rect(rect, CornerRadius::same(5), if selected { theme::TINT_CYAN } else if resp.hovered() { theme::FIELD } else { Color32::TRANSPARENT }, Stroke::new(1.0, if selected { theme::CYAN_DIM } else { Color32::TRANSPARENT }), StrokeKind::Inside);
                let y = rect.center().y;
                p.circle_filled(Pos2::new(rect.left() + px(10.0), y), px(4.0), decision_color(c.review.decision));
                p.text(Pos2::new(rect.left() + px(22.0), y), egui::Align2::LEFT_CENTER, format!("#{:02}", c.info.index), theme::mono(11.5), theme::LABEL);
                let len = p.text(Pos2::new(rect.right() - px(8.0), y), egui::Align2::RIGHT_CENTER, format!("{:.0}s", c.info.duration), theme::mono(11.0), theme::DIM);
                let title = c.review.title.clone().or_else(|| c.info.ai.as_ref().map(|a| a.title.clone())).unwrap_or_else(|| c.info.reasons());
                let x = rect.left() + px(54.0);
                let mut job = egui::text::LayoutJob::simple_singleline(title.clone(), theme::font(13.0, Weight::Medium), theme::TEXT);
                job.wrap = egui::text::TextWrapping::truncate_at_width((len.left() - px(8.0) - x).max(0.0));
                p.galley(Pos2::new(x, y - px(9.0)), p.layout_job(job), theme::TEXT);
                let resp = resp.on_hover_text(title);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    select(app, &c.dir);
                }
                ui.add_space(px(2.0));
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
        let mut p = ClipPlayer::new(ffmpeg, &file, c.info.duration, vertical);
        p.show_at(0.0); // a first frame instead of a black box
        app.studio.player = Some(p);
        app.studio.texture = None;
    }
    theme::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height(ui.available_height());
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
        // The picture takes all the height the controls leave.
        let aspect = p.size.0 as f32 / p.size.1 as f32;
        let max_h = (ui.available_height() - px(44.0)).max(px(160.0));
        let w = ui.available_width().min(max_h * aspect);
        let h = w / aspect;
        let (frame_rect, frame_resp) = ui.allocate_exact_size(vec2(ui.available_width(), max_h), Sense::click());
        let video = Rect::from_center_size(frame_rect.center(), vec2(w, h));
        let painter = ui.painter();
        painter.rect_filled(frame_rect, CornerRadius::same(6), Color32::BLACK);
        match &app.studio.texture {
            Some(t) => {
                painter.image(t.id(), video, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            }
            None => {
                let msg = lock(&p.error).clone().unwrap_or_else(|| if p.waiting() { "Loading…".into() } else { "Press play (Space)".into() });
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
                if playing {
                    let audio = app.audio.get_or_insert_with(crate::engine::player::AudioOut::open).as_ref();
                    p.play_from(t, audio);
                } else {
                    p.show_at(t);
                }
            }
        });
        if playing || p.waiting() {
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
    match app.studio.tab {
        SideTab::Decide => {
            decide(app, ui, c);
            signals(ui, c);
        }
        SideTab::YouTube => youtube(app, ui, c, &suggested),
        SideTab::Notes => notes(app, ui, c),
    }
}

fn decide(app: &mut App, ui: &mut Ui, c: &ClipEntry) {
    theme::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_header(ui, "Your decision", Some((c.review.decision.as_str(), decision_color(c.review.decision))));
        ui.add_space(px(4.0));
        // Three equal buttons across the card.
        ui.columns(3, |cols| {
            for (ui, (d, label, key, color)) in cols.iter_mut().zip([(Decision::Keep, "Keep", "A", theme::GREEN), (Decision::Discard, "Discard", "X", theme::RED), (Decision::Pending, "Undecided", "U", theme::MUTED)]) {
                let on = c.review.decision == d;
                let b = egui::Button::new(RichText::new(format!("{label}  {key}")).font(theme::font(12.5, Weight::Bold)).color(if on { theme::ON_ACCENT } else { color }))
                    .fill(if on { color } else { theme::FIELD })
                    .stroke(Stroke::new(1.0, color.gamma_multiply(0.7)))
                    .corner_radius(theme::RADIUS);
                if ui.add_sized([ui.available_width(), px(32.0)], b).clicked() {
                    save_review(app, c, d);
                }
            }
        });
    });
    ui.add_space(px(8.0));
}

fn youtube(app: &mut App, ui: &mut Ui, c: &ClipEntry, suggested: &str) {
    theme::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_label(ui, "For YouTube");
        ui.add_space(px(2.0));
        ui.horizontal(|ui| {
            ui.label(RichText::new("YouTube title").font(theme::font(12.0, Weight::SemiBold)).color(theme::TEXT_2));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let n = if app.studio.title.is_empty() { suggested.chars().count() } else { app.studio.title.chars().count() };
                ui.label(theme::m(format!("{n}/100"), 11.0, if n > 100 { theme::RED_TEXT } else { theme::MUTED }));
            });
        });
        ui.add(egui::TextEdit::singleline(&mut app.studio.title).hint_text(suggested).desired_width(f32::INFINITY).char_limit(100));
        ui.label(RichText::new("Description").font(theme::font(12.0, Weight::SemiBold)).color(theme::TEXT_2));
        ui.add(egui::TextEdit::multiline(&mut app.studio.description).hint_text("empty: the template, with the model's summary").desired_rows(5).desired_width(f32::INFINITY));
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
            let title = if app.studio.title.trim().is_empty() { suggested.to_owned() } else { app.studio.title.clone() };
            app.dialogs.open_publish(&c.dir, title, app.engine.settings().youtube.privacy);
        }
        for (file, url) in &c.published {
            ui.horizontal(|ui| {
                ui.label(theme::m(file.clone(), 11.5, theme::MUTED));
                ui.hyperlink_to(RichText::new(url).font(theme::mono(11.5)), url);
            });
        }
    });
}

fn notes(app: &mut App, ui: &mut Ui, c: &ClipEntry) {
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
    } else {
        ui.label(RichText::new("No model notes for this clip.").color(theme::MUTED));
        ui.add_space(px(8.0));
    }
    if let Some(t) = c.transcript.as_ref().filter(|t| !t.trim().is_empty()) {
        theme::card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::section_label(ui, "What was said");
            ui.label(RichText::new(t).color(theme::TEXT_2));
        });
        ui.add_space(px(8.0));
    }
    if theme::icon_text_button(ui, Icon::Folder, "Open the clip folder", theme::TEXT_2).clicked() {
        app.engine.open_path(&c.dir);
    }
}

fn signals(ui: &mut Ui, c: &ClipEntry) {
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
}

/// DECIDE  YOUTUBE  NOTES, above the inspector.
fn side_tabs(app: &mut App, ui: &mut Ui) {
    let all = [SideTab::Decide, SideTab::YouTube, SideTab::Notes];
    let items = [
        theme::Tab { icon: None, label: "Decide", badge: None },
        theme::Tab { icon: None, label: "YouTube", badge: None },
        theme::Tab { icon: None, label: "Notes", badge: None },
    ];
    let selected = all.iter().position(|t| *t == app.studio.tab).unwrap_or(0);
    let r = ui.allocate_ui(vec2(ui.available_width(), theme::header_h()), |ui| {
        ui.set_min_size(vec2(ui.available_width(), theme::header_h()));
        theme::tabs(ui, &items, selected)
    });
    theme::header_line(ui.painter(), r.response.rect);
    if let Some(i) = r.inner {
        app.studio.tab = all[i];
    }
}

/// The whole recording with every clip in place; click a clip to open it.
/// The amber line is the playhead of the open clip.
fn timeline(app: &mut App, ui: &mut Ui, entry: &crate::engine::LibraryEntry) {
    let end = entry.clips.iter().map(|c| c.info.start + c.info.duration).fold(entry.duration, f64::max).max(1.0);
    let rect = ui.max_rect().shrink2(vec2(px(14.0), px(8.0)));
    let p = ui.painter_at(ui.max_rect());
    p.text(rect.left_top(), egui::Align2::LEFT_TOP, "RECORDING", theme::font(11.0, Weight::Bold), theme::LABEL);
    p.text(Pos2::new(rect.left() + px(86.0), rect.top()), egui::Align2::LEFT_TOP, "every clip in place · click one to open it", theme::font(11.5, Weight::Regular), theme::DIM);
    let track = Rect::from_min_max(Pos2::new(rect.left(), rect.top() + px(22.0)), Pos2::new(rect.right(), rect.bottom() - px(14.0)));
    p.rect_filled(track, CornerRadius::same(4), theme::PANEL_2);
    let x_at = |t: f64| track.left() + track.width() * (t / end).clamp(0.0, 1.0) as f32;
    // Hour (or 10-minute, for short recordings) ticks.
    let step = if end > 2.0 * 3600.0 { 3600.0 } else { 600.0 };
    let mut t = 0.0;
    while t <= end {
        let x = x_at(t);
        p.line_segment([Pos2::new(x, track.bottom()), Pos2::new(x, track.bottom() + px(3.0))], Stroke::new(1.0, theme::LINE_3));
        // The end labels stay inside the strip.
        let align = if x < track.left() + px(40.0) {
            egui::Align2::LEFT_TOP
        } else if x > track.right() - px(40.0) {
            egui::Align2::RIGHT_TOP
        } else {
            egui::Align2::CENTER_TOP
        };
        p.text(Pos2::new(x, track.bottom() + px(3.0)), align, format_hms(secs_f64(t)), theme::mono(10.0), theme::DIM);
        t += step;
    }
    let mut open = None;
    for c in &entry.clips {
        let x0 = x_at(c.info.start);
        let block = Rect::from_min_max(Pos2::new(x0, track.top() + px(5.0)), Pos2::new((x_at(c.info.start + c.info.duration)).max(x0 + px(6.0)), track.bottom() - px(5.0)));
        let id = ui.scope_id().with(("tl", &c.dir));
        let resp = ui.interact(block.expand(px(2.0)), id, Sense::click()).on_hover_text(format!("#{:02} · {} · {:.0}s", c.info.index, format_hms(secs_f64(c.info.start)), c.info.duration));
        let selected = app.studio.clip.as_ref() == Some(&c.dir);
        let color = decision_color(c.review.decision);
        p.rect_filled(block, CornerRadius::same(2), if resp.hovered() { color.gamma_multiply(1.3) } else { color });
        if selected {
            p.rect_stroke(block.expand(px(2.0)), CornerRadius::same(3), Stroke::new(px(2.0), theme::CYAN_LIT), StrokeKind::Outside);
        }
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            open = Some(c.dir.clone());
        }
    }
    if let Some(c) = app.studio.clip.as_ref().and_then(|d| entry.clips.iter().find(|x| &x.dir == d)) {
        let pos = app.studio.player.as_ref().map_or(0.0, ClipPlayer::position);
        let x = x_at(c.info.start + pos);
        p.line_segment([Pos2::new(x, track.top() - px(2.0)), Pos2::new(x, track.bottom() + px(2.0))], Stroke::new(px(2.0), theme::AMBER));
    }
    if let Some(d) = open {
        select(app, &d);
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
