//! The stage: a 3 x 2 grid of recording slots with live previews.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, vec2,
};
use kickcapture_core::util::{format_bytes, format_hms};

use crate::{
    app::App,
    engine::{
        MAX_SLOTS, SlotSource, SlotState, lock,
        preview::{HEIGHT, Preview, PreviewStatus, WIDTH},
    },
    theme::{self, px, Icon, Weight},
};

const COLS: usize = 3;
const ROWS: usize = 2;

#[derive(Default)]
pub struct GridUi {
    textures: HashMap<u64, (TextureHandle, u64)>,
    rates: HashMap<u64, (Instant, u64, f64)>,
}

impl std::fmt::Debug for GridUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GridUi").field("textures", &self.textures.len()).finish()
    }
}

/// What a cell shows (copied out of the shared state, so no lock is held
/// while drawing).
struct CellView {
    id: u64,
    channel: String,
    source: SlotSource,
    state: SlotState,
    summary: String,
    started: Instant,
    live: Option<kickcapture_pipeline::watch::LiveRecording>,
    preview: Option<std::sync::Arc<Preview>>,
    preview_off: bool,
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let minimized = ui.ctx().input(|i| i.viewport().minimized.unwrap_or(false));
    manage_previews(app, ui.ctx(), minimized);

    let cells: Vec<CellView> = lock(&app.engine.slots)
        .iter()
        .map(|s| CellView {
            id: s.id,
            channel: s.channel.clone(),
            source: s.source,
            state: s.state.clone(),
            summary: s.summary.clone(),
            started: s.started,
            live: s.live.clone(),
            preview: s.preview.clone(),
            preview_off: s.preview_off,
        })
        .collect();
    app.grid.textures.retain(|id, _| cells.iter().any(|c| c.id == *id));

    let gap = px(10.0);
    let avail = ui.available_size();
    let cell_w = ((avail.x - gap * (COLS as f32 - 1.0)) / COLS as f32).max(px(160.0));
    let cell_h = ((avail.y - gap * (ROWS as f32 - 1.0)) / ROWS as f32).max(px(120.0));
    let origin = ui.cursor().min;
    for i in 0..MAX_SLOTS {
        let (col, row) = (i % COLS, i / COLS);
        let rect = Rect::from_min_size(origin + vec2(col as f32 * (cell_w + gap), row as f32 * (cell_h + gap)), vec2(cell_w, cell_h));
        match cells.get(i) {
            Some(c) => cell(app, ui, rect, c),
            None => empty_cell(ui, rect, i),
        }
    }
    ui.allocate_rect(Rect::from_min_size(origin, vec2(avail.x, ROWS as f32 * cell_h + gap)), Sense::hover());
}

/// Starts previews for visible recordings, stops them when hidden or turned off.
fn manage_previews(app: &mut App, ctx: &egui::Context, minimized: bool) {
    let want = app.prefs.previews && !minimized;
    let ffmpeg = app.engine.settings().render.ffmpeg.clone().or_else(crate::assets::bundled_ffmpeg).unwrap_or_else(|| "ffmpeg".into());
    let mut slots = lock(&app.engine.slots);
    for s in slots.iter_mut() {
        let should = want && !s.preview_off && s.state.is_active();
        match (&s.preview, should, &s.live) {
            (None, true, Some(live)) => s.preview = Some(Preview::start(&app.engine.rt, &live.tap, ffmpeg.clone(), ctx.clone())),
            (Some(_), false, _) => s.preview = None,
            _ => {}
        }
    }
}

fn cell(app: &mut App, ui: &mut Ui, rect: Rect, c: &CellView) {
    let resp = ui.interact(rect, ui.scope_id().with(("cell", c.id)), Sense::hover());
    let p = ui.painter_at(rect);
    let active = c.state.is_active();
    let border = match &c.state {
        SlotState::Recording => theme::LINE_3,
        SlotState::Starting => theme::CYAN_DIM,
        SlotState::Finished(_) => theme::LINE_2,
        SlotState::Failed(_) => theme::RED.gamma_multiply(0.5),
    };
    p.rect(rect, CornerRadius::same(8), Color32::from_rgb(3, 5, 8), Stroke::new(1.0, border), StrokeKind::Inside);

    // The picture (letterboxed 16:9).
    let video = fit_16_9(rect.shrink(1.0));
    let mut has_frame = false;
    if let Some(prev) = &c.preview {
        let seen = app.grid.textures.get(&c.id).map_or(0, |t| t.1);
        if let Some((gen_, frame)) = prev.frame_since(seen) {
            let img = ColorImage::from_rgba_unmultiplied([WIDTH, HEIGHT], &frame.rgba);
            match app.grid.textures.get_mut(&c.id) {
                Some((tex, g)) => {
                    tex.set(img, TextureOptions::LINEAR);
                    *g = gen_;
                }
                None => {
                    let tex = ui.ctx().load_texture(format!("preview-{}", c.id), img, TextureOptions::LINEAR);
                    app.grid.textures.insert(c.id, (tex, gen_));
                }
            }
        }
        if let Some((tex, _)) = app.grid.textures.get(&c.id) {
            p.image(tex.id(), video, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            has_frame = true;
        }
        if !has_frame {
            let st = lock(&prev.status).clone();
            let msg = match st {
                PreviewStatus::Unavailable(e) => format!("no preview: {e}"),
                _ => "preview starts with the first recorded segment".into(),
            };
            theme::centered_text(&p, video, &msg, theme::mono(11.0), theme::DIM);
        }
    } else if active {
        let msg = if c.preview_off || !app.prefs.previews { "preview off" } else { "connecting..." };
        theme::centered_text(&p, video, msg, theme::mono(11.0), theme::DIM);
    }

    // Top: REC · channel · source; quality on the right.
    let top = Rect::from_min_size(rect.min, vec2(rect.width(), px(34.0)));
    p.rect_filled(top, CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 }, Color32::from_black_alpha(if has_frame { 150 } else { 0 }));
    let mut x = rect.left() + px(12.0);
    let y = rect.top() + px(17.0);
    let (badge, color) = match &c.state {
        SlotState::Recording => ("REC", theme::RED),
        SlotState::Starting => ("STARTING", theme::CYAN),
        SlotState::Finished(_) => ("DONE", theme::GREEN),
        SlotState::Failed(_) => ("FAILED", theme::RED),
    };
    let blink = matches!(c.state, SlotState::Recording) && (ui.input(|i| i.time) % 1.4) < 0.9;
    theme::dot(&p, Pos2::new(x + px(3.0), y), if blink || !matches!(c.state, SlotState::Recording) { color } else { color.gamma_multiply(0.35) }, 3.5);
    x += px(12.0);
    let g = p.layout_no_wrap(badge.into(), theme::mono_bold(11.0), color);
    let w = g.size().x;
    p.galley(Pos2::new(x, y - g.size().y / 2.0), g, color);
    x += w + px(10.0);
    p.text(Pos2::new(x, y), egui::Align2::LEFT_CENTER, &c.channel, theme::font(14.0, Weight::Bold), theme::TEXT);
    let source = match c.source {
        SlotSource::Manual => "",
        SlotSource::Watch => "WATCH",
        SlotSource::Recover => "RESUMED",
    };
    let view = c.live.as_ref().map(|l| l.view.borrow().clone());
    let quality = view.as_ref().and_then(|v| v.quality_label.clone()).unwrap_or_else(|| c.summary.clone());
    p.text(Pos2::new(rect.right() - px(12.0), y), egui::Align2::RIGHT_CENTER, quality, theme::mono(11.0), theme::TEXT_2);
    if !source.is_empty() {
        p.text(Pos2::new(rect.right() - px(12.0), y + px(14.0)), egui::Align2::RIGHT_CENTER, source, theme::mono_bold(9.5), theme::CYAN);
    }

    // Bottom: stats, status and actions.
    let bottom = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - px(58.0)), rect.max);
    p.rect_filled(bottom, CornerRadius { nw: 0, ne: 0, sw: 8, se: 8 }, Color32::from_black_alpha(if has_frame { 170 } else { 0 }));
    match &c.state {
        SlotState::Recording | SlotState::Starting => {
            if let Some(live) = &c.live {
                let m = live.metrics.snapshot();
                let now = Instant::now();
                let rate = {
                    let e = app.grid.rates.entry(c.id).or_insert((now, m.network_bytes, 0.0));
                    let dt = now.duration_since(e.0).as_secs_f64();
                    if dt >= 2.0 {
                        e.2 = (m.network_bytes.saturating_sub(e.1)) as f64 * 8.0 / dt / 1e6;
                        *e = (now, m.network_bytes, e.2);
                    }
                    e.2
                };
                let dur = Duration::from_millis(m.recorded_ms);
                let mut stats = vec![
                    (format_hms(dur), theme::TEXT),
                    (format_bytes(m.recorded_bytes), theme::TEXT_2),
                    (format!("{rate:.1} Mb/s"), theme::CYAN),
                    (format!("{} seg", m.segments_downloaded), theme::TEXT_2),
                ];
                if m.segments_missing > 0 {
                    stats.push((format!("{} missing", m.segments_missing), theme::RED_TEXT));
                }
                if m.chat_messages > 0 {
                    stats.push((format!("{} chat", m.chat_messages), theme::MUTED));
                }
                // As many stats as fit left of the buttons.
                let limit = rect.right() - px(12.0);
                let mut sx = rect.left() + px(12.0);
                for (t, col) in stats {
                    let g = p.layout_no_wrap(t, theme::mono(11.5), col);
                    let w = g.size().x;
                    if sx + w > limit {
                        break;
                    }
                    p.galley(Pos2::new(sx, bottom.top() + px(8.0)), g, col);
                    sx += w + px(12.0);
                }
            }
            let status = view
                .as_ref()
                .map(|v| {
                    let s = v.status.map(|s| s.label().to_owned()).unwrap_or_else(|| "starting".into());
                    match &v.note {
                        Some(n) => format!("{s} · {n}"),
                        None => s,
                    }
                })
                .unwrap_or_else(|| format!("started {}s ago", c.started.elapsed().as_secs()));
            // One line, clear of the buttons.
            let g = p.layout(status, theme::font(11.5, Weight::Regular), theme::MUTED, (rect.width() - px(110.0)).max(px(40.0)));
            let first: String = g.rows.first().map(|r| r.text()).unwrap_or_default();
            let more = if g.rows.len() > 1 { "…" } else { "" };
            p.text(Pos2::new(rect.left() + px(12.0), bottom.top() + px(34.0)), egui::Align2::LEFT_TOP, format!("{}{more}", first.trim_end()), theme::font(11.5, Weight::Regular), theme::MUTED);
            // Actions (bottom right).
            let mut ui_actions = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(Pos2::new(rect.right() - px(80.0), bottom.top() + px(22.0)), Pos2::new(rect.right() - px(10.0), bottom.bottom() - px(6.0)))).layout(egui::Layout::right_to_left(egui::Align::Center)));
            let stop_tip = if c.source == SlotSource::Watch { "Stop recording and stop watching this channel" } else { "Stop recording (finishes in-flight segments)" };
            if theme::icon_button(&mut ui_actions, Icon::Stop, stop_tip, theme::RED).clicked() {
                if c.source == SlotSource::Watch {
                    app.engine.stop_watch(&c.channel);
                } else {
                    app.engine.stop_slot(c.id);
                }
            }
            let (icon, tip) = if c.preview_off { (Icon::Play, "Show the preview") } else { (Icon::Pause, "Hide the preview (saves CPU)") };
            if theme::icon_button(&mut ui_actions, icon, tip, theme::TEXT_2).clicked()
                && let Some(s) = lock(&app.engine.slots).iter_mut().find(|s| s.id == c.id)
            {
                s.preview_off = !s.preview_off;
                if s.preview_off {
                    s.preview = None;
                }
            }
        }
        SlotState::Finished(report) => {
            let line = format!("{} · {}", format_hms(Duration::from_secs_f64(report.duration_secs.max(0.0))), format_bytes(report.bytes));
            let missing = if report.missing > 0 { format!("{} missing", report.missing) } else { "no gaps".into() };
            let center = video.center() - vec2(0.0, px(20.0));
            theme::centered_text(&p, Rect::from_center_size(center - vec2(0.0, px(22.0)), vec2(video.width(), px(18.0))), &report.status.label().to_uppercase(), theme::mono_bold(12.0), if report.missing > 0 { theme::AMBER } else { theme::GREEN });
            theme::centered_text(&p, Rect::from_center_size(center, vec2(video.width(), px(18.0))), &format!("{line} · {missing}"), theme::mono(11.5), theme::TEXT_2);
            theme::centered_text(&p, Rect::from_center_size(center + vec2(0.0, px(20.0)), vec2(video.width(), px(18.0))), &report.end_reason.to_string(), theme::font(11.5, Weight::Regular), theme::MUTED);
            let dir = report.dir.clone();
            let mut row = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(Rect::from_min_max(Pos2::new(rect.left() + px(10.0), bottom.top() + px(14.0)), Pos2::new(rect.right() - px(10.0), bottom.bottom() - px(8.0))))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            let clip_ok = report.outputs.iter().any(|o| o.filename.ends_with(".ts"));
            if clip_ok && theme::icon_text_button(&mut row, Icon::Scissors, "Clip it", theme::CYAN).on_hover_text("Transcribe, find moments, cut and render Shorts").clicked() {
                app.dialogs.open_clip(&dir);
            }
            if theme::icon_text_button(&mut row, Icon::Film, "Studio", theme::TEXT).clicked() {
                app.open_studio(dir.clone());
            }
            if theme::icon_button(&mut row, Icon::Folder, "Open the folder", theme::TEXT_2).clicked() {
                app.engine.open_path(&dir);
            }
            row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::icon_button(ui, Icon::Close, "Remove from the grid", theme::MUTED).clicked() {
                    app.engine.dismiss_slot(c.id);
                }
            });
        }
        SlotState::Failed(why) => {
            let g = p.layout(why.clone(), theme::font(12.0, Weight::Regular), theme::RED_TEXT, video.width() - px(40.0));
            let pos = video.center() - g.size() / 2.0;
            p.galley(pos, g, theme::RED_TEXT);
            let mut row = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(Rect::from_min_max(Pos2::new(rect.left() + px(10.0), bottom.top() + px(14.0)), Pos2::new(rect.right() - px(10.0), bottom.bottom() - px(8.0))))
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            if theme::icon_button(&mut row, Icon::Close, "Remove from the grid", theme::MUTED).clicked() {
                app.engine.dismiss_slot(c.id);
            }
        }
    }
    if resp.hovered() {
        p.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.0, theme::CYAN_DIM), StrokeKind::Inside);
    }
}

fn empty_cell(ui: &mut Ui, rect: Rect, i: usize) {
    let p = ui.painter_at(rect);
    p.rect(rect, CornerRadius::same(8), theme::BG.gamma_multiply(0.6), Stroke::NONE, StrokeKind::Inside);
    // Dashed outline.
    let r = rect.shrink(1.0);
    let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    for w in pts.windows(2) {
        p.extend(egui::Shape::dashed_line(&[w[0], w[1]], Stroke::new(1.0, theme::LINE_2), px(6.0), px(5.0)));
    }
    theme::centered_text(&p, Rect::from_center_size(rect.center() - vec2(0.0, px(10.0)), vec2(rect.width(), px(16.0))), &format!("SLOT {}", i + 1), theme::mono_bold(11.0), theme::DIM);
    theme::centered_text(
        &p,
        Rect::from_center_size(rect.center() + vec2(0.0, px(10.0)), vec2(rect.width(), px(16.0))),
        "right-click a live channel to record",
        theme::font(11.5, Weight::Regular),
        theme::DIM,
    );
}

fn fit_16_9(r: Rect) -> Rect {
    let (w, h) = (r.width(), r.height());
    let size = if w / h > 16.0 / 9.0 { vec2(h * 16.0 / 9.0, h) } else { vec2(w, w * 9.0 / 16.0) };
    Rect::from_center_size(r.center(), size)
}
