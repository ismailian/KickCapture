//! The look: GlobEye's control-center tokens (near-black stage, cyan accent,
//! Plus Jakarta Sans for the interface, JetBrains Mono for data), fonts
//! loaded from the `assets/fonts` folder next to the executable, and the
//! small widgets every panel uses.

use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Pos2, Rect, Response, RichText,
    Sense, Shape, Stroke, StrokeKind, TextStyle, Ui, Vec2, Visuals, vec2,
};

// Colour tokens (GlobEye's design tokens).
pub const BG: Color32 = Color32::from_rgb(0x07, 0x0A, 0x0F);
pub const PANEL: Color32 = Color32::from_rgb(0x0A, 0x0F, 0x17);
pub const FEED: Color32 = Color32::from_rgb(0x09, 0x0D, 0x14);
pub const FIELD: Color32 = Color32::from_rgb(0x0E, 0x16, 0x21);
pub const ELEV: Color32 = Color32::from_rgb(0x0B, 0x13, 0x1D);
pub const LINE: Color32 = Color32::from_rgb(0x16, 0x20, 0x2C);
pub const LINE_2: Color32 = Color32::from_rgb(0x1E, 0x2A, 0x39);
pub const LINE_3: Color32 = Color32::from_rgb(0x22, 0x30, 0x42);
pub const GRID: Color32 = Color32::from_rgb(0x0E, 0x1A, 0x26);
pub const TEXT: Color32 = Color32::from_rgb(0xE6, 0xED, 0xF5);
pub const TEXT_2: Color32 = Color32::from_rgb(0xC2, 0xCD, 0xDC);
pub const MUTED: Color32 = Color32::from_rgb(0x8A, 0x97, 0xA8);
pub const LABEL: Color32 = Color32::from_rgb(0x85, 0x92, 0xA4);
pub const DIM: Color32 = Color32::from_rgb(0x6E, 0x7A, 0x8C);
pub const CYAN: Color32 = Color32::from_rgb(0x3B, 0xE3, 0xD6);
pub const CYAN_DIM: Color32 = Color32::from_rgb(0x1C, 0x8F, 0x8A);
pub const CYAN_LIT: Color32 = Color32::from_rgb(0x6C, 0xF0, 0xE6);
pub const AMBER: Color32 = Color32::from_rgb(0xF6, 0xB2, 0x3D);
pub const RED: Color32 = Color32::from_rgb(0xFF, 0x5C, 0x6C);
pub const RED_TEXT: Color32 = Color32::from_rgb(0xFF, 0x7A, 0x86);
pub const GREEN: Color32 = Color32::from_rgb(0x45, 0xD4, 0x83);
pub const PURPLE: Color32 = Color32::from_rgb(0xB3, 0x8B, 0xFF);
pub const TINT_CYAN: Color32 = Color32::from_rgb(0x10, 0x28, 0x24);
pub const TINT_CYAN_2: Color32 = Color32::from_rgb(0x17, 0x32, 0x3A);
pub const ON_ACCENT: Color32 = Color32::from_rgb(0x04, 0x10, 0x14);

pub const RADIUS: u8 = 6;

/// The app is compact: every size is 0.9 of its natural value. Applied to
/// the sizes themselves (fonts, spacing, widgets), never as a UI zoom.
pub const SCALE: f32 = 0.9;

/// A length in the app's compact scale.
pub fn px(v: f32) -> f32 {
    v * SCALE
}

/// Font families beyond egui's two.
pub fn sans(weight: Weight) -> FontFamily {
    FontFamily::Name(weight.name().into())
}

pub fn mono_family(bold: bool) -> FontFamily {
    FontFamily::Name(if bold { "mono-bold" } else { "mono" }.into())
}

#[derive(Debug, Clone, Copy)]
pub enum Weight {
    Regular,
    Medium,
    SemiBold,
    Bold,
    ExtraBold,
}

impl Weight {
    fn name(self) -> &'static str {
        match self {
            Self::Regular => "sans",
            Self::Medium => "sans-medium",
            Self::SemiBold => "sans-semibold",
            Self::Bold => "sans-bold",
            Self::ExtraBold => "sans-extrabold",
        }
    }
}

pub fn font(size: f32, weight: Weight) -> FontId {
    FontId::new(px(size), sans(weight))
}

pub fn mono(size: f32) -> FontId {
    FontId::new(px(size), mono_family(false))
}

pub fn mono_bold(size: f32) -> FontId {
    FontId::new(px(size), mono_family(true))
}

/// Installs the fonts from `<assets>/fonts` (falls back to egui's own fonts
/// for anything missing, so the app always starts).
pub fn install_fonts(ctx: &egui::Context, fonts_dir: &std::path::Path) {
    let mut fonts = FontDefinitions::default();
    let files: &[(&str, &str)] = &[
        ("sans", "PlusJakartaSans-Regular.ttf"),
        ("sans-medium", "PlusJakartaSans-Medium.ttf"),
        ("sans-semibold", "PlusJakartaSans-SemiBold.ttf"),
        ("sans-bold", "PlusJakartaSans-Bold.ttf"),
        ("sans-extrabold", "PlusJakartaSans-ExtraBold.ttf"),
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
        // Symbols / emoji / CJK coverage from egui's defaults.
        family.extend(if name.starts_with("mono") { fallback_mono.clone() } else { fallback_prop.clone() });
        fonts.families.insert(FontFamily::Name((*name).into()), family);
    }
    if fonts.font_data.contains_key("sans") {
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "sans".into());
    }
    if fonts.font_data.contains_key("mono") {
        fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "mono".into());
    }
    ctx.set_fonts(fonts);
}

/// Dark visuals and text styles.
pub fn install_style(ctx: &egui::Context) {
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, font(11.0, Weight::Regular)),
            (TextStyle::Body, font(13.5, Weight::Regular)),
            (TextStyle::Button, font(13.0, Weight::SemiBold)),
            (TextStyle::Heading, font(18.0, Weight::Bold)),
            (TextStyle::Monospace, mono(12.5)),
        ]
        .into();
        s.spacing.item_spacing = vec2(px(8.0), px(6.0));
        s.spacing.button_padding = vec2(px(12.0), px(6.0));
        s.spacing.interact_size = vec2(px(32.0), px(28.0));
        s.spacing.icon_width = px(14.0);
        s.spacing.icon_width_inner = px(8.0);
        s.spacing.icon_spacing = px(6.0);
        s.spacing.indent = px(18.0);
        s.spacing.scroll.bar_width = px(6.0);
        s.spacing.scroll.floating = true;
        let mut v = Visuals::dark();
        v.panel_fill = PANEL;
        v.window_fill = ELEV;
        v.window_stroke = Stroke::new(1.0, LINE_2);
        v.window_corner_radius = CornerRadius::same(10);
        v.extreme_bg_color = FIELD;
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
        w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_2);
        w.inactive.bg_fill = FIELD;
        w.inactive.weak_bg_fill = FIELD;
        w.inactive.bg_stroke = Stroke::new(1.0, LINE_2);
        w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        w.hovered.bg_fill = TINT_CYAN;
        w.hovered.weak_bg_fill = TINT_CYAN;
        w.hovered.bg_stroke = Stroke::new(1.0, CYAN_DIM);
        w.hovered.fg_stroke = Stroke::new(1.0, TEXT);
        w.active.bg_fill = TINT_CYAN_2;
        w.active.weak_bg_fill = TINT_CYAN_2;
        w.active.bg_stroke = Stroke::new(1.0, CYAN);
        w.active.fg_stroke = Stroke::new(1.0, TEXT);
        w.open.bg_fill = TINT_CYAN;
        w.open.weak_bg_fill = TINT_CYAN;
        for x in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            x.corner_radius = r;
        }
        v.text_cursor.stroke = Stroke::new(2.0, CYAN);
        s.visuals = v;
    });
}

/// An upper-case, letter-spaced section label (`QUERY`, `RESULTS`).
pub fn section_label(ui: &mut Ui, text: &str) {
    ui.label(spaced(text, 10.5, LABEL, Weight::Bold));
}

/// Upper-case text with extra letter spacing.
pub fn spaced(text: &str, size: f32, color: Color32, weight: Weight) -> RichText {
    let t: String = text.to_uppercase().chars().flat_map(|c| [c, '\u{200A}']).collect();
    RichText::new(t.trim_end_matches('\u{200A}')).font(font(size, weight)).color(color)
}

/// A section header row: label on the left, an optional accent tag on the right.
pub fn section_header(ui: &mut Ui, label: &str, right: Option<(&str, Color32)>) {
    ui.horizontal(|ui| {
        section_label(ui, label);
        if let Some((t, c)) = right {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(spaced(t, 10.5, c, Weight::Bold));
            });
        }
    });
}

/// The filled cyan call-to-action button (`RUN SEARCH`).
pub fn primary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let (fill, fg) = if enabled { (CYAN, ON_ACCENT) } else { (LINE_2, DIM) };
    let b = egui::Button::new(spaced(text, 12.0, fg, Weight::Bold)).fill(fill).stroke(Stroke::NONE).corner_radius(RADIUS);
    ui.add_enabled(enabled, b)
}

/// A dark outlined button (`COPY IP`, `SHODAN ↗`).
pub fn ghost_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(spaced(text, 11.0, TEXT, Weight::Bold)).fill(FIELD).stroke(Stroke::new(1.0, LINE_3)).corner_radius(RADIUS))
}

/// A red-outlined button for destructive actions.
pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(spaced(text, 11.0, RED_TEXT, Weight::Bold)).fill(FIELD).stroke(Stroke::new(1.0, RED)).corner_radius(RADIUS))
}

/// A small tag (`VULN`, `NEW`): coloured text on a tinted background.
pub fn tag(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_uppercase(), mono_bold(10.0), color);
    let size = galley.size() + vec2(px(10.0), px(4.0));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(3), color.gamma_multiply(0.12), Stroke::new(1.0, color.gamma_multiply(0.45)), StrokeKind::Inside);
    p.galley(rect.min + vec2(px(5.0), px(2.0)), galley, color);
    resp
}

/// A selectable chip (`Country`, `Vuln`).
pub fn chip(ui: &mut Ui, text: &str, selected: bool) -> Response {
    let color = if selected { AMBER } else { TEXT_2 };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), mono(11.0), color);
    let size = galley.size() + vec2(px(14.0), px(8.0));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let (fill, stroke) = if selected {
        (AMBER.gamma_multiply(0.12), AMBER.gamma_multiply(0.6))
    } else if resp.hovered() {
        (TINT_CYAN, CYAN_DIM)
    } else {
        (FIELD, LINE_3)
    };
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(4), fill, Stroke::new(1.0, stroke), StrokeKind::Inside);
    p.galley(rect.min + vec2(px(7.0), px(4.0)), galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A segmented control (`2D MAP | 3D GLOBE`); returns the clicked index.
pub fn segmented(ui: &mut Ui, items: &[&str], selected: usize) -> Option<usize> {
    let mut clicked = None;
    egui::Frame::new().fill(FIELD).stroke(Stroke::new(1.0, LINE_2)).corner_radius(RADIUS).inner_margin(3).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            // Inside a right-to-left row the items are added in reverse, so
            // they still read left to right.
            let mut order: Vec<(usize, &&str)> = items.iter().enumerate().collect();
            if ui.layout().prefer_right_to_left() {
                order.reverse();
            }
            for (i, item) in order {
                let on = i == selected;
                let text = spaced(item, 11.0, if on { CYAN } else { MUTED }, Weight::Bold);
                let b = egui::Button::new(text)
                    .fill(if on { TINT_CYAN_2 } else { Color32::TRANSPARENT })
                    .stroke(Stroke::NONE)
                    .corner_radius(4);
                if ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    clicked = Some(i);
                }
            }
        });
    });
    clicked
}

/// A status dot with a soft glow.
pub fn dot(painter: &egui::Painter, center: Pos2, color: Color32, r: f32) {
    let r = px(r);
    painter.circle_filled(center, r * 2.2, color.gamma_multiply(0.15));
    painter.circle_filled(center, r, color);
}

/// A thin labelled bar (`3389 · rdp ... 46%`).
pub fn meter(ui: &mut Ui, fraction: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), px(4.0)), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), LINE);
    let mut fill = rect;
    fill.set_width((rect.width() * fraction.clamp(0.0, 1.0)).max(if fraction > 0.0 { 3.0 } else { 0.0 }));
    p.rect_filled(fill, CornerRadius::same(2), color);
}

/// A key/value row in mono (`Port ......... 3389 · RDP`).
pub fn kv(ui: &mut Ui, key: &str, value: impl Into<RichText>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(key).font(font(12.5, Weight::Regular)).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(value.into());
        });
    });
}

/// Mono text in a colour.
pub fn m(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text).font(mono(size)).color(color)
}

/// The faint 40 px stage grid.
pub fn paint_stage_grid(painter: &egui::Painter, rect: Rect) {
    painter.rect_filled(rect, CornerRadius::ZERO, BG);
    let step = px(40.0);
    let color = GRID.gamma_multiply(0.55);
    let mut x = rect.left() - (rect.left() % step);
    while x < rect.right() {
        painter.line_segment([Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())], Stroke::new(1.0, color));
        x += step;
    }
    let mut y = rect.top() - (rect.top() % step);
    while y < rect.bottom() {
        painter.line_segment([Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)], Stroke::new(1.0, color));
        y += step;
    }
}

/// Line icons drawn with the painter (no emoji, no icon font).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Plus,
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
}

pub fn paint_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) / 2.0;
    let st = Stroke::new(1.6, color);
    match icon {
        Icon::Plus => {
            painter.line_segment([c - vec2(s * 0.6, 0.0), c + vec2(s * 0.6, 0.0)], st);
            painter.line_segment([c - vec2(0.0, s * 0.6), c + vec2(0.0, s * 0.6)], st);
        }
        Icon::Record => {
            painter.circle_filled(c, s * 0.55, color);
        }
        Icon::Stop => {
            painter.rect_filled(Rect::from_center_size(c, Vec2::splat(s * 1.05)), CornerRadius::same(2), color);
        }
        Icon::Eye => {
            let pts: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let t = i as f32 / 16.0 * std::f32::consts::PI;
                    c + vec2(-s * 0.8 * t.cos(), -s * 0.45 * t.sin())
                })
                .chain((0..=16).map(|i| {
                    let t = i as f32 / 16.0 * std::f32::consts::PI;
                    c + vec2(s * 0.8 * t.cos(), s * 0.45 * t.sin())
                }))
                .collect();
            painter.add(Shape::closed_line(pts, st));
            painter.circle_filled(c, s * 0.22, color);
        }
        Icon::Gear => {
            painter.circle_stroke(c, s * 0.38, st);
            for i in 0..8 {
                let a = i as f32 / 8.0 * std::f32::consts::TAU;
                let d = vec2(a.cos(), a.sin());
                painter.line_segment([c + d * s * 0.55, c + d * s * 0.8], Stroke::new(2.2, color));
            }
        }
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![c + vec2(-s * 0.4, -s * 0.6), c + vec2(s * 0.6, 0.0), c + vec2(-s * 0.4, s * 0.6)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Pause => {
            for dx in [-0.3, 0.3] {
                painter.rect_filled(Rect::from_center_size(c + vec2(s * dx, 0.0), vec2(s * 0.28, s * 1.2)), CornerRadius::same(1), color);
            }
        }
        Icon::Close => {
            painter.line_segment([c + vec2(-s * 0.5, -s * 0.5), c + vec2(s * 0.5, s * 0.5)], st);
            painter.line_segment([c + vec2(s * 0.5, -s * 0.5), c + vec2(-s * 0.5, s * 0.5)], st);
        }
        Icon::Folder => {
            let r = Rect::from_center_size(c + vec2(0.0, s * 0.1), vec2(s * 1.6, s * 1.1));
            painter.rect_stroke(r, CornerRadius::same(2), st, StrokeKind::Middle);
            painter.line_segment([r.left_top() + vec2(0.0, 0.0), r.left_top() + vec2(s * 0.6, 0.0)], Stroke::new(2.4, color));
        }
        Icon::Scissors => {
            painter.circle_stroke(c + vec2(-s * 0.45, s * 0.45), s * 0.25, st);
            painter.circle_stroke(c + vec2(s * 0.45, s * 0.45), s * 0.25, st);
            painter.line_segment([c + vec2(-s * 0.3, s * 0.25), c + vec2(s * 0.45, -s * 0.7)], st);
            painter.line_segment([c + vec2(s * 0.3, s * 0.25), c + vec2(-s * 0.45, -s * 0.7)], st);
        }
        Icon::Upload => {
            painter.line_segment([c + vec2(0.0, s * 0.4), c + vec2(0.0, -s * 0.7)], st);
            painter.line_segment([c + vec2(0.0, -s * 0.7), c + vec2(-s * 0.4, -s * 0.3)], st);
            painter.line_segment([c + vec2(0.0, -s * 0.7), c + vec2(s * 0.4, -s * 0.3)], st);
            painter.line_segment([c + vec2(-s * 0.7, s * 0.7), c + vec2(s * 0.7, s * 0.7)], st);
        }
        Icon::Check => {
            painter.add(Shape::line(vec![c + vec2(-s * 0.55, 0.0), c + vec2(-s * 0.15, s * 0.45), c + vec2(s * 0.6, -s * 0.45)], st));
        }
        Icon::Refresh => {
            let pts: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let a = 0.6 + i as f32 / 20.0 * 4.9;
                    c + vec2(a.cos(), a.sin()) * s * 0.6
                })
                .collect();
            let end = *pts.last().unwrap_or(&c);
            painter.add(Shape::line(pts, st));
            painter.line_segment([end, end + vec2(s * 0.35, -s * 0.05)], st);
            painter.line_segment([end, end + vec2(0.0, s * 0.35)], st);
        }
        Icon::Film => {
            let r = Rect::from_center_size(c, vec2(s * 1.6, s * 1.2));
            painter.rect_stroke(r, CornerRadius::same(2), st, StrokeKind::Middle);
            painter.add(Shape::convex_polygon(
                vec![c + vec2(-s * 0.2, -s * 0.3), c + vec2(s * 0.35, 0.0), c + vec2(-s * 0.2, s * 0.3)],
                color,
                Stroke::NONE,
            ));
        }
    }
}

/// A square icon button with a tooltip (icon-only buttons always get one).
pub fn icon_button(ui: &mut Ui, icon: Icon, tooltip: &str, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(px(28.0)), Sense::click());
    let p = ui.painter();
    let fill = if resp.hovered() { TINT_CYAN } else { FIELD };
    let stroke = if resp.hovered() { CYAN_DIM } else { LINE_2 };
    p.rect(rect, CornerRadius::same(RADIUS), fill, Stroke::new(1.0, stroke), StrokeKind::Inside);
    if resp.has_focus() {
        p.rect_stroke(rect.expand(2.0), CornerRadius::same(RADIUS + 2), Stroke::new(1.5, CYAN), StrokeKind::Outside);
    }
    paint_icon(p, rect.shrink(px(7.0)), icon, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tooltip)
}

/// An icon followed by spaced text, as one button.
pub fn icon_text_button(ui: &mut Ui, icon: Icon, text: &str, color: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(spaced_plain(text), font(11.0, Weight::Bold), color);
    let size = vec2(galley.size().x + px(38.0), px(28.0));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    let fill = if resp.hovered() { TINT_CYAN } else { FIELD };
    p.rect(rect, CornerRadius::same(RADIUS), fill, Stroke::new(1.0, if resp.hovered() { CYAN_DIM } else { LINE_3 }), StrokeKind::Inside);
    paint_icon(p, Rect::from_center_size(rect.left_center() + vec2(px(15.0), 0.0), Vec2::splat(px(13.0))), icon, color);
    p.galley(Pos2::new(rect.left() + px(28.0), rect.center().y - galley.size().y / 2.0), galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn spaced_plain(text: &str) -> String {
    let t: String = text.to_uppercase().chars().flat_map(|c| [c, '\u{200A}']).collect();
    t.trim_end_matches('\u{200A}').to_owned()
}

/// Text centred in a rect.
pub fn centered_text(painter: &egui::Painter, rect: Rect, text: &str, font: FontId, color: Color32) {
    painter.text(rect.center(), Align2::CENTER_CENTER, text, font, color);
}

/// Panel frames.
pub fn side_frame() -> egui::Frame {
    egui::Frame::new().fill(PANEL).inner_margin(Margin::symmetric(14, 12)).stroke(Stroke::new(1.0, LINE))
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::new().fill(ELEV).stroke(Stroke::new(1.0, LINE_2)).corner_radius(8).inner_margin(Margin::same(11))
}

/// A horizontal hairline across the panel.
pub fn hairline(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect.expand2(vec2(16.0, 0.0)), CornerRadius::ZERO, LINE);
}
