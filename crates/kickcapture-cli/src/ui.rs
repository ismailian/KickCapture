//! Terminal presentation: banner, in-place live status, watch overview,
//! summaries. When stderr is not a terminal (service, pipe, log file) the
//! in-place display is replaced by a status line every minute.

use std::{
    fmt::Write as _,
    io::IsTerminal,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use kickcapture_core::{
    monitor::{Metrics, MetricsSnapshot},
    recorder::{RecorderView, RecordingReport, RecordingStatus},
    storage::RecordingLayout,
    util::{format_bytes, format_hms, secs_f64},
};
use tokio::{sync::watch, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::logging;

const BANNER: &str = r"
  _  ___      _    ____            _
 | |/ (_) ___| | _/ ___|__ _ _ __ | |_ _   _ _ __ ___
 | ' /| |/ __| |/ / |   / _` | '_ \| __| | | | '__/ _ \
 | . \| | (__|   <| |__| (_| | |_) | |_| |_| | | |  __/
 |_|\_\_|\___|_|\_\\____\__,_| .__/ \__|\__,_|_|  \___|
                             |_|";

/// Interval of plain status lines when stderr is not a terminal.
const PLAIN_STATUS_EVERY: Duration = Duration::from_secs(60);

pub fn banner() {
    if std::io::stderr().is_terminal() {
        eprintln!("{BANNER}\n\n KickCapture v{}\n", env!("CARGO_PKG_VERSION"));
    }
}

fn is_tty() -> bool {
    std::io::stderr().is_terminal()
}

fn new_display() -> MultiProgress {
    let target = if is_tty() { ProgressDrawTarget::stderr_with_hz(4) } else { ProgressDrawTarget::hidden() };
    let multi = MultiProgress::with_draw_target(target);
    logging::set_active(Some(multi.clone()));
    multi
}

fn text_bar(multi: &MultiProgress) -> ProgressBar {
    let bar = multi.add(ProgressBar::new_spinner());
    bar.set_style(ProgressStyle::with_template("{msg}").expect("static template"));
    bar
}

/// Network throughput from successive byte counters, smoothed (EWMA) so
/// segment-sized bursts do not make the number jump around.
#[derive(Debug, Default)]
struct RateMeter {
    prev: Option<(Instant, u64)>,
    bps: f64,
}

impl RateMeter {
    fn update(&mut self, bytes: u64) -> f64 {
        let now = Instant::now();
        if let Some((t, b)) = self.prev {
            let dt = now.duration_since(t).as_secs_f64().max(1e-3);
            let inst = bytes.saturating_sub(b) as f64 * 8.0 / dt;
            self.bps = if self.bps == 0.0 { inst } else { self.bps * 0.8 + inst * 0.2 };
        }
        self.prev = Some((now, bytes));
        self.bps
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

fn one_line(v: &RecorderView, s: &MetricsSnapshot, bps: f64) -> String {
    format!(
        "{} {}  {}  {} seg  {} missing  {:.1} Mbps{}",
        v.status.map_or("STARTING", RecordingStatus::label),
        format_hms(Duration::from_millis(s.recorded_ms)),
        format_bytes(s.recorded_bytes),
        s.segments_downloaded,
        s.segments_missing,
        bps / 1e6,
        v.quality.as_ref().map(|q| format!("  ({})", q.name)).unwrap_or_default()
    )
}

/// Live status block for a single recording, redrawn in place once per second.
pub struct LiveDisplay {
    multi: MultiProgress,
    task: JoinHandle<()>,
    stop: CancellationToken,
}

impl LiveDisplay {
    pub fn start(view: watch::Receiver<RecorderView>, metrics: Arc<Metrics>) -> Self {
        let multi = new_display();
        let bar = text_bar(&multi);
        let stop = CancellationToken::new();
        let task = tokio::spawn(render_loop(bar, view, metrics, stop.clone()));
        Self { multi, task, stop }
    }

    pub async fn finish(self) {
        self.stop.cancel();
        let _ = self.task.await;
        let _ = self.multi.clear();
        logging::set_active(None);
    }
}

async fn render_loop(
    bar: ProgressBar,
    view: watch::Receiver<RecorderView>,
    metrics: Arc<Metrics>,
    stop: CancellationToken,
) {
    let tty = is_tty();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut rate = RateMeter::default();
    let mut last_plain = Instant::now();
    loop {
        tokio::select! {
            () = stop.cancelled() => {
                bar.finish_and_clear();
                return;
            }
            _ = tick.tick() => {}
        }
        let snap = metrics.snapshot();
        let bps = rate.update(snap.network_bytes);
        let v = view.borrow().clone();
        if tty {
            bar.set_message(render(&v, &snap, bps));
        } else if last_plain.elapsed() >= PLAIN_STATUS_EVERY {
            last_plain = Instant::now();
            tracing::info!("{}: {}", v.channel, one_line(&v, &snap, bps));
        }
    }
}

/// What a watched channel is doing right now.
#[derive(Debug)]
pub enum ChannelPhase {
    Checking,
    Waiting { next_check: Instant, note: String },
    Recording { view: watch::Receiver<RecorderView>, metrics: Arc<Metrics> },
    Stopped(String),
}

#[derive(Debug)]
pub struct ChannelState {
    pub phase: ChannelPhase,
    pub recordings: u32,
}

impl ChannelState {
    pub fn new() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self { phase: ChannelPhase::Checking, recordings: 0 }))
    }
}

/// One line per watched channel, redrawn in place once per second.
pub struct WatchDisplay {
    multi: MultiProgress,
    task: JoinHandle<()>,
    stop: CancellationToken,
}

impl WatchDisplay {
    pub fn start(channels: Vec<(String, Arc<Mutex<ChannelState>>)>) -> Self {
        let multi = new_display();
        let header = text_bar(&multi);
        header.set_message(format!(" Watching {} channel(s). Press Ctrl+C to stop.\n", channels.len()));
        let rows: Vec<_> = channels.into_iter().map(|(name, st)| (name, st, text_bar(&multi), RateMeter::default())).collect();
        let stop = CancellationToken::new();
        let s = stop.clone();
        let task = tokio::spawn(async move {
            let mut rows = rows;
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    () = s.cancelled() => return,
                    _ = tick.tick() => {}
                }
                if !is_tty() {
                    continue; // events are logged by the watch loop instead
                }
                let width = rows.iter().map(|r| r.0.len()).max().unwrap_or(8).max(8);
                for (name, state, bar, rate) in &mut rows {
                    let st = state.lock().unwrap_or_else(|p| p.into_inner());
                    let text = match &st.phase {
                        ChannelPhase::Checking => {
                            rate.reset();
                            "checking...".to_owned()
                        }
                        ChannelPhase::Waiting { next_check, note } => {
                            rate.reset();
                            let secs = next_check.saturating_duration_since(Instant::now()).as_secs();
                            format!("{note}, next check in {secs}s")
                        }
                        ChannelPhase::Recording { view, metrics } => {
                            let snap = metrics.snapshot();
                            let bps = rate.update(snap.network_bytes);
                            one_line(&view.borrow(), &snap, bps)
                        }
                        ChannelPhase::Stopped(why) => format!("stopped: {why}"),
                    };
                    let done = match st.recordings {
                        0 => String::new(),
                        n => format!("  [{n} recorded]"),
                    };
                    bar.set_message(format!(" {name:<width$}  {text}{done}"));
                }
            }
        });
        Self { multi, task, stop }
    }

    pub async fn finish(self) {
        self.stop.cancel();
        let _ = self.task.await;
        let _ = self.multi.clear();
        logging::set_active(None);
    }
}

fn render(v: &RecorderView, s: &MetricsSnapshot, rate_bps: f64) -> String {
    let mut out = String::with_capacity(512);
    let status = v.status.map_or("STARTING", RecordingStatus::label);
    let _ = writeln!(out, " Channel:       {}", v.channel);
    if let Some(t) = &v.title {
        let t: String = t.chars().take(70).collect();
        let _ = writeln!(out, " Title:         {t}");
    }
    if let (Some(q), Some(label)) = (&v.quality, &v.quality_label) {
        let _ = writeln!(out, " Quality:       {label} ({})", q.name);
    }
    if let Some(m) = v.media_type {
        let _ = writeln!(out, " Container:     {}", m.label());
        if let Some(dir) = &v.dir {
            let _ = writeln!(out, " Output:        {}", dir.join(RecordingLayout::output_name(m, 1)).display());
        }
    }
    out.push('\n');
    let _ = writeln!(out, " Duration:      {}", format_hms(Duration::from_millis(s.recorded_ms)));
    let _ = writeln!(out, " Downloaded:    {}", format_bytes(s.recorded_bytes));
    let _ = writeln!(out, " Segments:      {}", s.segments_downloaded);
    let _ = writeln!(out, " Missing:       {}", s.segments_missing);
    if s.chat_messages > 0 {
        let _ = writeln!(out, " Chat:          {} messages", s.chat_messages);
    }
    if s.retries > 0 || s.segments_failed > 0 {
        let _ = writeln!(out, " Retries:       {} ({} failed attempts)", s.retries, s.segments_failed);
    }
    let _ = writeln!(out, " Network:       {:.1} Mbps", rate_bps / 1e6);
    match Metrics::since_last_segment_secs(s) {
        Some(secs) if secs >= 10 => {
            let _ = writeln!(out, " Status:        {status} (no new segment for {secs}s)");
        }
        _ => {
            let _ = writeln!(out, " Status:        {status}");
        }
    }
    if let Some(note) = &v.note {
        let _ = writeln!(out, " Note:          {note}");
    }
    out.push_str("\n Press Ctrl+C to stop gracefully.");
    out
}

pub fn print_report(r: &RecordingReport) {
    let mut out = String::new();
    let _ = writeln!(out, "\n Recording {} ({})", r.status, r.end_reason);
    let _ = writeln!(out, " Directory:     {}", r.dir.display());
    for o in &r.outputs {
        let _ = writeln!(
            out,
            " Output:        {} ({}, {} segments{})",
            r.dir.join(&o.filename).display(),
            format_bytes(o.size),
            o.segments,
            if o.verified { ", verified" } else { ", NOT verified" }
        );
    }
    let _ = writeln!(out, " Duration:      {}", format_hms(secs_f64(r.duration_secs)));
    let _ = writeln!(out, " Size:          {}", format_bytes(r.bytes));
    let _ = writeln!(out, " Segments:      {}", r.segments);
    let _ = writeln!(out, " Missing:       {}", r.missing);
    for (epoch, a, b) in r.gaps.iter().take(20) {
        if a == b {
            let _ = writeln!(out, "   gap: epoch {epoch}, sequence {a}");
        } else {
            let _ = writeln!(out, "   gap: epoch {epoch}, sequences {a}-{b} ({} segments)", b - a + 1);
        }
    }
    if r.gaps.len() > 20 {
        let _ = writeln!(out, "   ... {} more gap ranges (see manifest.json)", r.gaps.len() - 20);
    }
    for w in &r.warnings {
        let _ = writeln!(out, " Warning:       {w}");
    }
    if r.missing > 0 {
        let _ = writeln!(out, "\n The recording is INCOMPLETE: missing segments are listed in manifest.json.");
    }
    eprint!("{out}");
}
