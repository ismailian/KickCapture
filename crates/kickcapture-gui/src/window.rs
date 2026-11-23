//! Main window placement: starts normal, 70 % x 80 % of the monitor,
//! centred on first launch, then where it was when the app last closed
//! (only if that spot is still on a connected monitor).

use eframe::egui::{self, Pos2, Rect, ViewportCommand, vec2};

pub const POS_KEY: &str = "window_pos";

#[derive(Debug, Default)]
pub struct Placement {
    pub placed: bool,
    pub saved_pos: Option<Pos2>,
    pub last_pos: Option<Pos2>,
}

impl Placement {
    /// Call every frame: sizes and positions the hidden window once, then
    /// tracks its position while it is in the normal state.
    pub fn update(&mut self, ctx: &egui::Context) {
        if !self.placed {
            let monitor = ctx.input(|i| i.viewport().monitor_size);
            let size = monitor.map_or(vec2(1440.0, 900.0), |m| vec2(m.x * 0.7, m.y * 0.8));
            let centered = monitor.map_or(Pos2::new(80.0, 60.0), |m| ((m - size) * 0.5).to_pos2());
            let pos = self.saved_pos.filter(|p| is_on_screen(ctx, Rect::from_min_size(*p, size))).unwrap_or(centered);
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            self.placed = true;
            ctx.request_repaint();
            return;
        }
        ctx.input(|i| {
            let v = i.viewport();
            let normal = !v.minimized.unwrap_or(false) && !v.maximized.unwrap_or(false) && !v.fullscreen.unwrap_or(false);
            if normal && let Some(r) = v.outer_rect {
                self.last_pos = Some(r.min);
            }
        });
    }
}

/// The title-bar strip must be on a monitor, so the window can be grabbed.
#[allow(unsafe_code)]
fn is_on_screen(ctx: &egui::Context, r: Rect) -> bool {
    let title = Rect::from_min_size(r.min, vec2(r.width(), 40.0));
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::RECT,
            Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect},
        };
        let ppp = ctx.native_pixels_per_point().unwrap_or(1.0);
        let rc = RECT {
            left: (title.min.x * ppp) as i32,
            top: (title.min.y * ppp) as i32,
            right: (title.max.x * ppp) as i32,
            bottom: (title.max.y * ppp) as i32,
        };
        // SAFETY: MonitorFromRect only reads the RECT it is given.
        unsafe { !MonitorFromRect(&rc, MONITOR_DEFAULTTONULL).is_null() }
    }
    #[cfg(not(windows))]
    {
        ctx.input(|i| i.viewport().monitor_size).is_some_and(|m| Rect::from_min_size(Pos2::ZERO, m).intersects(title))
    }
}
