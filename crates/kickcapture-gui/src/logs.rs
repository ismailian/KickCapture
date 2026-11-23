//! Log capture for the LOGS tab: a tracing layer that keeps the last lines
//! in memory (bounded), plus a daily log file next to the configuration.

use std::{
    collections::VecDeque,
    fmt::Write as _,
    sync::{Arc, Mutex},
};

use chrono::{DateTime, Local};
use tracing::{Event, Level, Subscriber, field::Visit};
use tracing_subscriber::{Layer, layer::Context};

const MAX_LINES: usize = 2000;

#[derive(Debug, Clone)]
pub struct LogLine {
    pub at: DateTime<Local>,
    pub level: Level,
    pub target: String,
    pub message: String,
}

/// The shared log buffer.
#[derive(Debug, Clone, Default)]
pub struct LogBuffer {
    inner: Arc<Mutex<LogInner>>,
}

#[derive(Debug, Default)]
struct LogInner {
    lines: VecDeque<LogLine>,
    /// Total lines ever received (to detect new ones cheaply).
    total: u64,
    warnings: u64,
}

impl LogBuffer {
    pub fn push(&self, line: LogLine) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if line.level <= Level::WARN {
            g.warnings += 1;
        }
        if g.lines.len() == MAX_LINES {
            g.lines.pop_front();
        }
        g.lines.push_back(line);
        g.total += 1;
    }

    /// Runs `f` over the buffered lines.
    pub fn with<R>(&self, f: impl FnOnce(&VecDeque<LogLine>) -> R) -> R {
        f(&self.inner.lock().unwrap_or_else(|e| e.into_inner()).lines)
    }

    pub fn counts(&self) -> (u64, u64) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.total, g.warnings)
    }

    pub fn clear(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.lines.clear();
        g.warnings = 0;
    }
}

/// The tracing layer feeding a [`LogBuffer`].
pub struct BufferLayer {
    pub buffer: LogBuffer,
    pub repaint: Arc<Mutex<Option<eframe::egui::Context>>>,
}

#[derive(Default)]
struct Fields {
    message: String,
    extra: String,
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            let _ = write!(self.extra, " {}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            let _ = write!(self.extra, " {}={value}", field.name());
        }
    }
}

impl<S: Subscriber> Layer<S> for BufferLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut f = Fields::default();
        event.record(&mut f);
        let target = event.metadata().target();
        let short = target.split("::").next().unwrap_or(target).trim_start_matches("kickcapture_").to_owned();
        self.buffer.push(LogLine {
            at: Local::now(),
            level: *event.metadata().level(),
            target: short,
            message: format!("{}{}", f.message, f.extra),
        });
        if let Some(ctx) = self.repaint.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }
}
