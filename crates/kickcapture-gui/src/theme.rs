//! The look, after SecureWire: slate panes, a teal accent, IBM Plex Sans for
//! the interface and JetBrains Mono for data (both loaded from
//! `assets/fonts` next to the executable), and the building blocks every
//! pane uses: full-width rows with the same side padding, collapsible
//! groups, key/value rows, tab strips, chips and a status bar.
//!
//! Everything is compact: sizes are 0.9 of their natural value, applied to
//! the sizes themselves (never a UI zoom), and lengths are whole pixels so
//! edges line up.

use std::sync::Arc;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Layout, Margin, Pos2, Rect,
    Response, RichText, Sense, Shape, Stroke, StrokeKind, TextStyle, Ui, UiBuilder, Vec2, Visuals, vec2,
};

// Colour tokens (sampled from SecureWire).
pub const BG: Color32 = Color32::from_rgb(0x0A, 0x10, 0x12); // centre stage
pub const BAR: Color32 = Color32::from_rgb(0x16, 0x1B, 0x20); // title and status bars
pub const PANEL: Color32 = Color32::from_rgb(0x10, 0x14, 0x19); // left / bottom panes
pub const PANEL_2: Color32 = Color32::from_rgb(0x13, 0x18, 0x1C); // right pane
pub const TAB_BG: Color32 = Color32::from_rgb(0x0D, 0x13, 0x16);
pub const ELEV: Color32 = Color32::from_rgb(0x18, 0x1E, 0x24);
pub const FIELD: Color32 = Color32::from_rgb(0x1A, 0x20, 0x27);
pub const CHIP: Color32 = Color32::from_rgb(0x1F, 0x28, 0x30);
pub const LINE: Color32 = Color32::from_rgb(0x23, 0x28, 0x2D);
pub const LINE_2: Color32 = Color32::from_rgb(0x2A, 0x31, 0x38);
pub const LINE_3: Color32 = Color32::from_rgb(0x35, 0x3A, 0x41);
pub const TEXT: Color32 = Color32::from_rgb(0xDE, 0xE3, 0xE8);
pub const TEXT_2: Color32 = Color32::from_rgb(0xC3, 0xCA, 0xD2);
pub const MUTED: Color32 = Color32::from_rgb(0x8E, 0x97, 0xA1);
pub const LABEL: Color32 = Color32::from_rgb(0x86, 0x8F, 0x99);
pub const DIM: Color32 = Color32::from_rgb(0x66, 0x6F, 0x79);
pub const CYAN: Color32 = Color32::from_rgb(0x4A, 0xC1, 0xB6);
pub const CYAN_DIM: Color32 = Color32::from_rgb(0x2E, 0x84, 0x7C);
pub const CYAN_LIT: Color32 = Color32::from_rgb(0x7A, 0xDB, 0xD1);
pub const AMBER: Color32 = Color32::from_rgb(0xE8, 0xA9, 0x3B);
pub const RED: Color32 = Color32::from_rgb(0xE5, 0x53, 0x4B);
pub const RED_TEXT: Color32 = Color32::from_rgb(0xF2, 0x7A, 0x6F);
pub const RED_BG: Color32 = Color32::from_rgb(0x3C, 0x19, 0x14);
pub const GREEN: Color32 = Color32::from_rgb(0x4C, 0xC3, 0x6E);
pub const BLUE: Color32 = Color32::from_rgb(0x5A, 0x9B, 0xE6);
pub const PURPLE: Color32 = Color32::from_rgb(0xB3, 0x8B, 0xFF);
pub const TINT_CYAN: Color32 = Color32::from_rgb(0x15, 0x2A, 0x2B);
pub const TINT_CYAN_2: Color32 = Color32::from_rgb(0x1A, 0x36, 0x36);
pub const ON_ACCENT: Color32 = Color32::from_rgb(0x06, 0x14, 0x14);

pub const RADIUS: u8 = 4;

/// Every size is 0.9 of its natural value.
pub const SCALE: f32 = 0.9;

/// A length in the app's compact scale, on whole pixels.
pub fn px(v: f32) -> f32 {
    (v * SCALE).round()
}

/// Side padding of every row in a pane.
pub fn pad() -> f32 {
    px(15.0)
}

#[derive(Debug, Clone, Copy)]
pub enum Weight {
    Regular,
    Medium,
    SemiBold,
    Bold,
}

impl Weight {
    fn name(self) -> &'static str {
        match self {
            Self::Regular => "sans",
            Self::Medium => "sans-medium",
            Self::SemiBold => "sans-semibold",
            Self::Bold => "sans-bold",
        }
    }
}

pub fn font(size: f32, weight: Weight) -> FontId {
    FontId::new(size * SCALE, FontFamily::Name(weight.name().into()))
}

pub fn mono(size: f32) -> FontId {
    FontId::new(size * SCALE, FontFamily::Name("mono".into()))
}

pub fn mono_bold(size: f32) -> FontId {
    FontId::new(size * SCALE, FontFamily::Name("mono-bold".into()))
}

/// System fonts tried as fallbacks (whichever exist).
const SYSTEM_FALLBACKS: &[&str] = &[
    "C:/Windows/Fonts/seguisym.ttf",
    "C:/Windows/Fonts/seguiemj.ttf",
    "C:/Windows/Fonts/msyh.ttc",
    "C:/Windows/Fonts/malgun.ttf",
    "C:/Windows/Fonts/YuGothM.ttc",
    "C:/Windows/Fonts/Nirmala.ttc",
    "C:/Windows/Fonts/Nirmala.ttf",
    "C:/Windows/Fonts/segoeui.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
];

/// Installs the fonts from `<assets>/fonts`; anything missing falls back to
/// egui's own fonts, so the app always starts.
pub fn install_fonts(ctx: &egui::Context, fonts_dir: &std::path::Path) {
    let mut fonts = FontDefinitions::default();
    let files: &[(&str, &str)] = &[
        ("sans", "IBMPlexSans-Regular.ttf"),
        ("sans-medium", "IBMPlexSans-Medium.ttf"),
        ("sans-semibold", "IBMPlexSans-SemiBold.ttf"),
        ("sans-bold", "IBMPlexSans-Bold.ttf"),
        ("mono", "JetBrainsMono-Regular.ttf"),
        ("mono-bold", "JetBrainsMono-Bold.ttf"),
    ];
    let fallback_prop = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let fallback_mono = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    for (name, file) in files {
        let mut family: Vec<String> = Vec::new();
        match std::fs::read(fonts_dir.join(file)) {
            Ok(bytes) => {
                fonts.font_data.insert((*name).to_owned(), Arc::new(FontData::from_owned(bytes)));
                family.push((*name).to_owned());
            }
            Err(e) => tracing::warn!(file, error = %e, "font missing; using the built-in font"),
        }
        // Symbols, emoji and other scripts from egui's defaults.
        family.extend(if name.starts_with("mono") { fallback_mono.clone() } else { fallback_prop.clone() });
        fonts.families.insert(FontFamily::Name((*name).into()), family);
    }
    // System fonts as the last fallbacks: chat brings every script and
    // symbol (CJK, Hangul, Arabic, Indic, emoji outlines, ...).
    let mut fallbacks = Vec::new();
    for (i, path) in SYSTEM_FALLBACKS.iter().enumerate() {
        if let Ok(bytes) = std::fs::read(path) {
            let name = format!("system-{i}");
            fonts.font_data.insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
            fallbacks.push(name);
        }
    }
    for family in fonts.families.values_mut() {
        family.extend(fallbacks.iter().cloned());
    }
    if fonts.font_data.contains_key("sans") {
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "sans".into());
    }
    if fonts.font_data.contains_key("mono") {
        fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "mono".into());
    }
    ctx.set_fonts(fonts);
}

/// Dark visuals, text styles and spacing.
pub fn install_style(ctx: &egui::Context) {
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, font(11.5, Weight::Regular)),
            (TextStyle::Body, font(14.0, Weight::Regular)),
            (TextStyle::Button, font(13.5, Weight::Medium)),
            (TextStyle::Heading, font(17.0, Weight::SemiBold)),
            (TextStyle::Monospace, mono(13.0)),
        ]
        .into();
        s.spacing.item_spacing = vec2(px(8.0), px(6.0));
        s.spacing.button_padding = vec2(px(10.0), px(4.0));
        s.spacing.interact_size = vec2(px(28.0), px(26.0));
        s.spacing.icon_width = px(14.0);
        s.spacing.icon_width_inner = px(8.0);
        s.spacing.icon_spacing = px(6.0);
        s.spacing.indent = px(16.0);
        s.spacing.combo_height = px(260.0);
        s.spacing.scroll.bar_width = px(6.0);
        s.spacing.scroll.floating = true;
        s.spacing.menu_margin = Margin::same(6);
        s.interaction.selectable_labels = false;
        let mut v = Visuals::dark();
        v.panel_fill = PANEL;
        v.window_fill = ELEV;
        v.window_stroke = Stroke::new(1.0, LINE_2);
        v.window_corner_radius = CornerRadius::same(6);
        v.menu_corner_radius = CornerRadius::same(6);
        v.extreme_bg_color = FIELD;
        v.text_edit_bg_color = Some(FIELD);
        v.faint_bg_color = ELEV;
        v.code_bg_color = FIELD;
        v.hyperlink_color = CYAN;
        v.selection.bg_fill = TINT_CYAN_2;
        v.selection.stroke = Stroke::new(1.0, CYAN);
        v.override_text_color = Some(TEXT);
        v.warn_fg_color = AMBER;
        v.error_fg_color = RED_TEXT;
        let r = CornerRadius::same(RADIUS);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = PANEL;
        w.noninteractive.weak_bg_fill = PANEL;
        w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_2);
        w.inactive.bg_fill = FIELD;
        w.inactive.weak_bg_fill = FIELD;
        w.inactive.bg_stroke = Stroke::new(1.0, LINE_2);
        w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        w.hovered.bg_fill = CHIP;
        w.hovered.weak_bg_fill = CHIP;
        w.hovered.bg_stroke = Stroke::new(1.0, LINE_3);
        w.hovered.fg_stroke = Stroke::new(1.0, TEXT);
        w.active.bg_fill = TINT_CYAN_2;
        w.active.weak_bg_fill = TINT_CYAN_2;
        w.active.bg_stroke = Stroke::new(1.0, CYAN);
        w.active.fg_stroke = Stroke::new(1.0, TEXT);
        w.open.bg_fill = CHIP;
        w.open.weak_bg_fill = CHIP;
        w.open.bg_stroke = Stroke::new(1.0, LINE_3);
        for x in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            x.corner_radius = r;
            x.expansion = 0.0;
        }
        v.text_cursor.stroke = Stroke::new(2.0, CYAN);
        s.visuals = v;
    });
}

// ---------------------------------------------------------------------------
// Rows and groups: the skeleton of every pane.

/// Allocates a full-width row of `height` and lays `add` out inside it with
/// the pane's side padding, vertically centred. The response senses clicks
/// (for selectable rows).
pub fn row<R>(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui) -> R) -> (Response, R) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    let inner = Rect::from_min_max(Pos2::new(rect.left() + pad(), rect.top()), Pos2::new(rect.right() - pad(), rect.bottom()));
    let mut child = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)));
    // Content wider than the row must not paint over the pane next to it.
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    let r = add(&mut child);
    (resp, r)
}

/// A full-width hairline.
pub fn hairline(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, LINE);
}

/// A pane's title row (`SYSTEM`, `WATCH`): small upper-case title, actions
/// on the right, a hairline below.
pub fn pane_header(ui: &mut Ui, title: &str, right: impl FnOnce(&mut Ui)) {
    let (resp, _) = row(ui, header_h(), |ui| {
        ui.label(RichText::new(title.to_uppercase()).font(font(12.5, Weight::Medium)).color(MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
    header_line(ui.painter(), resp.rect);
}

/// Height of every top header (side panes and the stream area), line
/// included, so their bottom lines meet.
pub fn header_h() -> f32 {
    px(40.0)
}

/// The 1 px line along the inside bottom of a header or tab strip.
pub fn header_line(painter: &egui::Painter, rect: Rect) {
    painter.rect_filled(Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - 1.0), rect.max), CornerRadius::ZERO, LINE);
}

/// A collapsible group (`Host`, `CPU`, `Services`): chevron, icon, title and
/// a right-hand note; returns whether it is open. The state is remembered.
pub fn group(ui: &mut Ui, id: &str, icon: Option<Icon>, title: &str, open_by_default: bool, right: impl FnOnce(&mut Ui)) -> bool {
    let key = egui::Id::unique(("group", id));
    let mut open = ui.data_mut(|d| *d.get_persisted_mut_or(key, open_by_default));
    let (resp, _) = row(ui, px(36.0), |ui| {
        let (r, _) = ui.allocate_exact_size(vec2(px(12.0), px(12.0)), Sense::hover());
        chevron(ui.painter(), r, open, MUTED);
        if let Some(i) = icon {
            let (r, _) = ui.allocate_exact_size(vec2(px(16.0), px(16.0)), Sense::hover());
            paint_icon(ui.painter(), r, i, MUTED);
        }
        ui.label(RichText::new(title).font(font(15.0, Weight::Regular)).color(TEXT));
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_persisted(key, open));
    }
    open
}

/// The hairline after a group's content.
pub fn group_end(ui: &mut Ui) {
    ui.add_space(px(6.0));
    hairline(ui);
}

/// `Kernel ........ 6.8.0-49-generic`: key in the label colour, value right.
pub fn kv(ui: &mut Ui, key: &str, value: impl Into<RichText>) {
    let value = value.into();
    row(ui, px(28.0), |ui| {
        ui.label(RichText::new(key).font(font(14.5, Weight::Regular)).color(LABEL));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(egui::Label::new(value).truncate());
        });
    });
}

/// A value for [`kv`] in the interface font.
pub fn val(text: impl Into<String>) -> RichText {
    RichText::new(text).font(font(14.5, Weight::Regular)).color(TEXT)
}

/// A value for [`kv`] in mono.
pub fn val_mono(text: impl Into<String>) -> RichText {
    RichText::new(text).font(mono(14.0)).color(TEXT)
}

/// Mono text in a colour.
pub fn m(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text).font(mono(size)).color(color)
}

/// A wrapped note paragraph with the pane's side padding.
pub fn note_row(ui: &mut Ui, text: &str) {
    egui::Frame::new().inner_margin(Margin { left: pad() as i8, right: pad() as i8, top: px(4.0) as i8, bottom: px(6.0) as i8 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(note(text)).wrap());
    });
}

/// A fixed-width, left-aligned, truncated cell in a row (table columns).
pub fn cell(ui: &mut Ui, width: f32, text: RichText) -> Response {
    ui.allocate_ui_with_layout(vec2(width, px(18.0)), Layout::left_to_right(Align::Center), |ui| {
        ui.set_width(width);
        ui.add(egui::Label::new(text).truncate())
    })
    .inner
}

/// Small muted note text.
pub fn note(text: impl Into<String>) -> RichText {
    RichText::new(text).font(font(12.5, Weight::Regular)).color(MUTED)
}

// ---------------------------------------------------------------------------
// Tabs, chips, buttons.

pub struct Tab<'a> {
    pub icon: Option<Icon>,
    pub label: &'a str,
    pub badge: Option<(String, Color32)>,
}

/// A tab strip (`LOGS  ALERTS 3  PROCESSES`): the selected tab is lighter
/// and underlined. Returns the clicked index.
pub fn tabs(ui: &mut Ui, items: &[Tab<'_>], selected: usize) -> Option<usize> {
    let mut clicked = None;
    // Span the strip's full height from its top (`ui.horizontal` would centre
    // a short row and push the tabs and their underline below the strip).
    let full = ui.available_rect_before_wrap();
    ui.scope_builder(UiBuilder::new().max_rect(full).layout(Layout::left_to_right(Align::Min)), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (i, t) in items.iter().enumerate() {
            let on = i == selected;
            let color = if on { TEXT } else { MUTED };
            let galley = ui.painter().layout_no_wrap(t.label.to_uppercase(), font(13.0, Weight::Medium), color);
            let badge = t.badge.as_ref().map(|(b, c)| (ui.painter().layout_no_wrap(b.clone(), font(11.5, Weight::Medium), *c), *c));
            let icon_w = if t.icon.is_some() { px(20.0) } else { 0.0 };
            let badge_w = badge.as_ref().map_or(0.0, |(g, _)| g.size().x + px(12.0));
            let w = px(14.0) + icon_w + galley.size().x + badge_w + px(14.0);
            let h = ui.available_height();
            let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
            let p = ui.painter();
            if resp.hovered() && !on {
                p.rect_filled(rect, CornerRadius::ZERO, ELEV);
            }
            let mut x = rect.left() + px(14.0);
            let cy = rect.center().y;
            if let Some(icon) = t.icon {
                paint_icon(p, Rect::from_center_size(Pos2::new(x + px(7.0), cy), Vec2::splat(px(14.0))), icon, color);
                x += icon_w;
            }
            let gh = galley.size().y;
            p.galley(Pos2::new(x, cy - gh / 2.0), galley.clone(), color);
            x += galley.size().x + px(6.0);
            if let Some((g, c)) = badge {
                let r = Rect::from_min_size(Pos2::new(x, cy - g.size().y / 2.0 - px(1.0)), g.size() + vec2(px(8.0), px(2.0)));
                p.rect_filled(r, CornerRadius::same(3), c.gamma_multiply(0.18));
                p.galley(r.min + vec2(px(4.0), px(1.0)), g, c);
            }
            if on {
                p.rect_filled(Rect::from_min_max(Pos2::new(rect.left() + px(6.0), rect.bottom() - 2.0), Pos2::new(rect.right() - px(6.0), rect.bottom())), CornerRadius::ZERO, CYAN);
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

/// A filter chip (`all`, `nginx`, `ERR`): optional colour square before
/// the label; the selected one is highlighted.
pub fn chip_dot(ui: &mut Ui, text: &str, selected: bool, dot: Option<Color32>, text_color: Option<Color32>) -> Response {
    let color = text_color.unwrap_or(if selected { TEXT } else { TEXT_2 });
    let galley = ui.painter().layout_no_wrap(text.to_owned(), mono(12.5), color);
    let dot_w = if dot.is_some() { px(14.0) } else { 0.0 };
    let size = vec2(galley.size().x + dot_w + px(18.0), px(26.0));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    let (fill, stroke) = if selected {
        (TINT_CYAN, Stroke::new(1.0, CYAN_DIM))
    } else if resp.hovered() {
        (LINE_2, Stroke::NONE)
    } else {
        (CHIP, Stroke::NONE)
    };
    p.rect(rect, CornerRadius::same(RADIUS), fill, stroke, StrokeKind::Inside);
    let mut x = rect.left() + px(9.0);
    if let Some(c) = dot {
        p.rect_filled(Rect::from_center_size(Pos2::new(x + px(4.0), rect.center().y), Vec2::splat(px(8.0))), CornerRadius::same(2), c);
        x += dot_w;
    }
    p.galley(Pos2::new(x, rect.center().y - galley.size().y / 2.0), galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A plain chip.
pub fn chip(ui: &mut Ui, text: &str, selected: bool) -> Response {
    chip_dot(ui, text, selected, None, None)
}

/// A small coloured tag (`ROOT`, `1 FAILED`, `UFW ACTIVE`).
pub fn tag(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_uppercase(), font(11.0, Weight::Medium), color);
    let size = galley.size() + vec2(px(10.0), px(4.0));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(3), color.gamma_multiply(0.16));
    p.galley(rect.min + vec2(px(5.0), px(2.0)), galley, color);
    resp
}

fn button(ui: &mut Ui, text: &str, fg: Color32, fill: Color32, stroke: Stroke, enabled: bool) -> Response {
    let b = egui::Button::new(RichText::new(text).font(font(13.5, Weight::Medium)).color(if enabled { fg } else { DIM }))
        .fill(if enabled { fill } else { FIELD })
        .stroke(if enabled { stroke } else { Stroke::new(1.0, LINE_2) })
        .corner_radius(RADIUS)
        .min_size(vec2(0.0, px(30.0)));
    ui.add_enabled(enabled, b).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The teal call to action.
pub fn primary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    button(ui, text, ON_ACCENT, CYAN, Stroke::NONE, enabled)
}

/// A small neutral button for pane headers.
pub fn small_button(ui: &mut Ui, text: &str) -> Response {
    let b = egui::Button::new(RichText::new(text).font(font(12.5, Weight::Medium)).color(TEXT_2))
        .fill(CHIP)
        .stroke(Stroke::NONE)
        .corner_radius(RADIUS)
        .min_size(vec2(0.0, px(24.0)));
    ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A pane's tab strip row (`LOGS  ALERTS 3 ...`) with a hairline below;
/// `add` fills it left to right.
pub fn strip(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), px(38.0)), Sense::hover());
    header_line(ui.painter(), rect);
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(px(4.0), 0.0))).layout(Layout::left_to_right(Align::Center)));
    add(&mut child);
}

/// A neutral button (`Unban`).
pub fn ghost_button(ui: &mut Ui, text: &str) -> Response {
    button(ui, text, TEXT, CHIP, Stroke::new(1.0, LINE_2), true)
}

/// A red-outlined button for stopping / cancelling.
pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    button(ui, text, RED_TEXT, RED_BG, Stroke::new(1.0, RED.gamma_multiply(0.6)), true)
}

/// A full-width primary button.
pub fn wide_primary(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let b = egui::Button::new(RichText::new(text).font(font(14.0, Weight::SemiBold)).color(if enabled { ON_ACCENT } else { DIM }))
        .fill(if enabled { CYAN } else { FIELD })
        .corner_radius(RADIUS);
    ui.add_enabled_ui(enabled, |ui| ui.add_sized([ui.available_width(), px(34.0)], b)).inner.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A bare icon button (title bar style) with a tooltip.
pub fn icon_button(ui: &mut Ui, icon: Icon, tooltip: &str, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(px(28.0)), Sense::click());
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(rect, CornerRadius::same(RADIUS), CHIP);
    }
    if resp.has_focus() {
        p.rect_stroke(rect, CornerRadius::same(RADIUS), Stroke::new(1.5, CYAN), StrokeKind::Inside);
    }
    paint_icon(p, rect.shrink(px(7.0)), icon, if resp.hovered() { TEXT } else { color });
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tooltip)
}

/// An icon followed by a label, as one neutral button.
pub fn icon_text_button(ui: &mut Ui, icon: Icon, text: &str, color: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font(13.5, Weight::Medium), color);
    let size = vec2(galley.size().x + px(36.0), px(30.0));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(RADIUS), if resp.hovered() { LINE_2 } else { CHIP }, Stroke::new(1.0, LINE_2), StrokeKind::Inside);
    paint_icon(p, Rect::from_center_size(rect.left_center() + vec2(px(14.0), 0.0), Vec2::splat(px(13.0))), icon, color);
    p.galley(Pos2::new(rect.left() + px(26.0), rect.center().y - galley.size().y / 2.0), galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// ---------------------------------------------------------------------------
// Small drawings.

/// A status dot.
pub fn dot(painter: &egui::Painter, center: Pos2, color: Color32, r: f32) {
    painter.circle_filled(center, (r * SCALE).max(2.0), color);
}


/// The centre stage background.
pub fn paint_stage(painter: &egui::Painter, rect: Rect) {
    painter.rect_filled(rect, CornerRadius::ZERO, BG);
}

/// Text centred in a rect.
pub fn centered_text(painter: &egui::Painter, rect: Rect, text: &str, font: FontId, color: Color32) {
    painter.text(rect.center(), Align2::CENTER_CENTER, text, font, color);
}

/// A `>`/`v` chevron.
pub fn chevron(painter: &egui::Painter, rect: Rect, open: bool, color: Color32) {
    let c = rect.center();
    let s = rect.width() / 2.0 * 0.55;
    let st = Stroke::new(1.4, color);
    if open {
        painter.add(Shape::line(vec![c + vec2(-s, -s * 0.5), c + vec2(0.0, s * 0.5), c + vec2(s, -s * 0.5)], st));
    } else {
        painter.add(Shape::line(vec![c + vec2(-s * 0.5, -s), c + vec2(s * 0.5, 0.0), c + vec2(-s * 0.5, s)], st));
    }
}

/// Line icons drawn with the painter (no emoji, no icon font).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Record,
    Stop,
    Eye,
    Gear,
    Play,
    Pause,
    Close,
    Folder,
    Scissors,
    Upload,
    Check,
    Refresh,
    Film,
    List,
    Chat,
    Bolt,
    Grid,
    Users,
    Library,
}

pub fn paint_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) / 2.0;
    let st = Stroke::new(1.4, color);
    match icon {
        Icon::Record => {
            painter.circle_filled(c, s * 0.55, color);
        }
        Icon::Stop => {
            painter.rect_filled(Rect::from_center_size(c, Vec2::splat(s * 1.1)), CornerRadius::same(2), color);
        }
        Icon::Eye => {
            let pts: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let t = i as f32 / 16.0 * std::f32::consts::PI;
                    c + vec2(-s * 0.9 * t.cos(), -s * 0.5 * t.sin())
                })
                .chain((0..=16).map(|i| {
                    let t = i as f32 / 16.0 * std::f32::consts::PI;
                    c + vec2(s * 0.9 * t.cos(), s * 0.5 * t.sin())
                }))
                .collect();
            painter.add(Shape::closed_line(pts, st));
            painter.circle_filled(c, s * 0.25, color);
        }
        Icon::Gear => {
            painter.circle_stroke(c, s * 0.42, st);
            for i in 0..8 {
                let a = i as f32 / 8.0 * std::f32::consts::TAU;
                let d = vec2(a.cos(), a.sin());
                painter.line_segment([c + d * s * 0.6, c + d * s * 0.9], Stroke::new(2.0, color));
            }
        }
        Icon::Play => {
            painter.add(Shape::convex_polygon(vec![c + vec2(-s * 0.45, -s * 0.65), c + vec2(s * 0.65, 0.0), c + vec2(-s * 0.45, s * 0.65)], color, Stroke::NONE));
        }
        Icon::Pause => {
            for dx in [-0.32, 0.32] {
                painter.rect_filled(Rect::from_center_size(c + vec2(s * dx, 0.0), vec2(s * 0.3, s * 1.3)), CornerRadius::same(1), color);
            }
        }
        Icon::Close => {
            painter.line_segment([c + vec2(-s * 0.55, -s * 0.55), c + vec2(s * 0.55, s * 0.55)], st);
            painter.line_segment([c + vec2(s * 0.55, -s * 0.55), c + vec2(-s * 0.55, s * 0.55)], st);
        }
        Icon::Folder => {
            let r = Rect::from_center_size(c + vec2(0.0, s * 0.1), vec2(s * 1.7, s * 1.2));
            painter.rect_stroke(r, CornerRadius::same(2), st, StrokeKind::Middle);
            painter.line_segment([r.left_top(), r.left_top() + vec2(s * 0.7, 0.0)], Stroke::new(2.4, color));
        }
        Icon::Scissors => {
            painter.circle_stroke(c + vec2(-s * 0.45, s * 0.5), s * 0.27, st);
            painter.circle_stroke(c + vec2(s * 0.45, s * 0.5), s * 0.27, st);
            painter.line_segment([c + vec2(-s * 0.3, s * 0.28), c + vec2(s * 0.45, -s * 0.75)], st);
            painter.line_segment([c + vec2(s * 0.3, s * 0.28), c + vec2(-s * 0.45, -s * 0.75)], st);
        }
        Icon::Upload => {
            painter.line_segment([c + vec2(0.0, s * 0.4), c + vec2(0.0, -s * 0.7)], st);
            painter.line_segment([c + vec2(0.0, -s * 0.7), c + vec2(-s * 0.4, -s * 0.3)], st);
            painter.line_segment([c + vec2(0.0, -s * 0.7), c + vec2(s * 0.4, -s * 0.3)], st);
            painter.line_segment([c + vec2(-s * 0.7, s * 0.75), c + vec2(s * 0.7, s * 0.75)], st);
        }
        Icon::Check => {
            painter.add(Shape::line(vec![c + vec2(-s * 0.55, 0.0), c + vec2(-s * 0.15, s * 0.45), c + vec2(s * 0.6, -s * 0.45)], Stroke::new(1.8, color)));
        }
        Icon::Refresh => {
            let pts: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let a = 0.6 + i as f32 / 20.0 * 4.9;
                    c + vec2(a.cos(), a.sin()) * s * 0.65
                })
                .collect();
            let end = *pts.last().unwrap_or(&c);
            painter.add(Shape::line(pts, st));
            painter.line_segment([end, end + vec2(s * 0.38, -s * 0.05)], st);
            painter.line_segment([end, end + vec2(0.0, s * 0.38)], st);
        }
        Icon::Film => {
            let r = Rect::from_center_size(c, vec2(s * 1.7, s * 1.3));
            painter.rect_stroke(r, CornerRadius::same(2), st, StrokeKind::Middle);
            painter.add(Shape::convex_polygon(vec![c + vec2(-s * 0.22, -s * 0.33), c + vec2(s * 0.38, 0.0), c + vec2(-s * 0.22, s * 0.33)], color, Stroke::NONE));
        }
        Icon::List => {
            for dy in [-0.55, 0.0, 0.55] {
                painter.circle_filled(c + vec2(-s * 0.7, s * dy), 1.3, color);
                painter.line_segment([c + vec2(-s * 0.35, s * dy), c + vec2(s * 0.8, s * dy)], st);
            }
        }
        Icon::Chat => {
            let r = Rect::from_center_size(c - vec2(0.0, s * 0.12), vec2(s * 1.7, s * 1.2));
            painter.rect_stroke(r, CornerRadius::same(3), st, StrokeKind::Middle);
            painter.add(Shape::line(vec![r.left_bottom() + vec2(s * 0.35, 0.0), r.left_bottom() + vec2(s * 0.25, s * 0.45), r.left_bottom() + vec2(s * 0.75, 0.0)], st));
        }
        Icon::Bolt => {
            painter.add(Shape::line(
                vec![c + vec2(s * 0.2, -s * 0.85), c + vec2(-s * 0.4, s * 0.1), c + vec2(s * 0.15, s * 0.1), c + vec2(-s * 0.2, s * 0.85)],
                st,
            ));
        }
        Icon::Grid => {
            let r = Rect::from_center_size(c, Vec2::splat(s * 1.6));
            painter.rect_stroke(r, CornerRadius::same(2), st, StrokeKind::Middle);
            painter.line_segment([Pos2::new(r.center().x, r.top()), Pos2::new(r.center().x, r.bottom())], st);
            painter.line_segment([Pos2::new(r.left(), r.center().y), Pos2::new(r.right(), r.center().y)], st);
        }
        Icon::Users => {
            painter.circle_stroke(c + vec2(0.0, -s * 0.35), s * 0.33, st);
            painter.add(Shape::line(
                (0..=12).map(|i| {
                    let a = std::f32::consts::PI + i as f32 / 12.0 * std::f32::consts::PI;
                    c + vec2(a.cos() * s * 0.7, s * 0.85 + a.sin() * s * 0.6)
                }).collect(),
                st,
            ));
        }
        Icon::Library => {
            for dx in [-0.55, -0.1] {
                painter.rect_stroke(Rect::from_center_size(c + vec2(s * dx, 0.0), vec2(s * 0.32, s * 1.6)), CornerRadius::same(1), st, StrokeKind::Middle);
            }
            painter.line_segment([c + vec2(s * 0.3, -s * 0.75), c + vec2(s * 0.7, s * 0.75)], st);
        }
    }
}

/// Frames.
/// A pane's frame: fill only. The panel's own separator line is the one
/// divider between panes (a frame stroke next to it would double it).
pub fn pane_frame(fill: Color32) -> egui::Frame {
    egui::Frame::new().fill(fill).inner_margin(Margin::ZERO)
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::new().fill(PANEL_2).stroke(Stroke::new(1.0, LINE)).corner_radius(6).inner_margin(Margin::same(12))
}

/// Upper-case label text (dialog and card section titles).
pub fn spaced(text: &str, size: f32, color: Color32, weight: Weight) -> RichText {
    RichText::new(text.to_uppercase()).font(font(size, weight)).color(color)
}

/// A small upper-case section title inside cards and dialogs.
pub fn section_label(ui: &mut Ui, text: &str) {
    ui.label(spaced(text, 12.0, MUTED, Weight::Medium));
}

/// A section title with a coloured note on the right.
pub fn section_header(ui: &mut Ui, label: &str, right: Option<(&str, Color32)>) {
    ui.horizontal(|ui| {
        section_label(ui, label);
        if let Some((t, c)) = right {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(spaced(t, 12.0, c, Weight::Medium));
            });
        }
    });
}
