//! The six recording slots and the watch loops that fill them.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use kickcapture_core::{
    Error,
    config::Settings,
    kick::KickResolver,
    monitor::Metrics,
    recorder::{RecordOptions, Recorder, RecordingReport, RecordingStatus},
    resolver::StreamResolver,
};
use kickcapture_pipeline::watch::{LiveRecording, WatchLoop, WatchObserver, WatchPhase};
use tokio_util::sync::CancellationToken;

use super::{Engine, FeedKind, MAX_SLOTS, lock, preview::Preview};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotSource {
    Manual,
    Watch,
    Recover,
}

#[derive(Debug, Clone)]
pub enum SlotState {
    Starting,
    Recording,
    Finished(Box<RecordingReport>),
    Failed(String),
}

impl SlotState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Starting | Self::Recording)
    }
}

pub struct Slot {
    pub id: u64,
    pub channel: String,
    pub source: SlotSource,
    pub state: SlotState,
    pub live: Option<LiveRecording>,
    pub cancel: CancellationToken,
    pub started: Instant,
    /// What was asked for (quality, limits), for the cell's subtitle.
    pub summary: String,
    pub preview: Option<Arc<Preview>>,
    /// The user turned the preview off for this slot.
    pub preview_off: bool,
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Slot").field("id", &self.id).field("channel", &self.channel).field("state", &self.state).finish()
    }
}

/// Options for a manual recording (everything `record` takes).
#[derive(Debug, Clone)]
pub struct RecordRequest {
    pub channel: String,
    pub quality: String,
    pub max_duration: Option<Duration>,
    pub max_size: Option<u64>,
    pub low_latency: bool,
    pub live_edge: Option<u32>,
    pub capture_chat: bool,
    pub assemble: bool,
    pub delete_segments: bool,
    pub concurrency: Option<usize>,
}

impl RecordRequest {
    pub fn new(channel: &str, settings: &Settings) -> Self {
        Self {
            channel: channel.to_owned(),
            quality: settings.recording.default_quality.clone(),
            max_duration: None,
            max_size: None,
            low_latency: settings.recording.low_latency,
            live_edge: settings.recording.live_edge,
            capture_chat: settings.recording.capture_chat,
            assemble: true,
            delete_segments: !settings.storage.preserve_segments,
            concurrency: None,
        }
    }

    /// The settings and options of the recording.
    pub fn apply(&self, settings: &Settings, output_dir: PathBuf) -> anyhow::Result<(Settings, RecordOptions)> {
        let mut s = settings.clone();
        s.recording.low_latency = self.low_latency;
        s.recording.live_edge = self.live_edge;
        s.recording.capture_chat = self.capture_chat;
        s.storage.preserve_segments = !self.delete_segments;
        if let Some(n) = self.concurrency {
            s.recording.segment_concurrency = n;
        }
        s.validate()?;
        let opts = RecordOptions {
            quality: self.quality.clone(),
            output_dir,
            max_duration: self.max_duration,
            max_size: self.max_size,
            assemble: self.assemble,
            continue_after: None,
        };
        Ok((s, opts))
    }

    pub fn summary(&self) -> String {
        let mut parts = vec![self.quality.clone()];
        if let Some(d) = self.max_duration {
            parts.push(format!("for {}", kickcapture_core::util::format_hms(d)));
        }
        if let Some(b) = self.max_size {
            parts.push(format!("up to {}", kickcapture_core::util::format_bytes(b)));
        }
        if self.low_latency {
            parts.push("low latency".into());
        }
        parts.join(" · ")
    }
}

/// A channel being watched.
#[derive(Debug)]
pub struct Watcher {
    pub channel: String,
    pub cancel: CancellationToken,
    pub phase: Arc<Mutex<WatchView>>,
}

/// The watch loop's phase, for the UI.
#[derive(Debug, Clone)]
pub enum WatchView {
    Checking,
    Waiting { next_check: Instant, note: String },
    Recording,
    Stopped(String),
}

impl Engine {
    pub fn active_slots(&self) -> usize {
        lock(&self.slots).iter().filter(|s| s.state.is_active()).count()
    }

    fn add_slot(&self, channel: &str, source: SlotSource, summary: String) -> Option<(u64, CancellationToken)> {
        let mut slots = lock(&self.slots);
        if slots.iter().filter(|s| s.state.is_active()).count() >= MAX_SLOTS {
            return None;
        }
        // A finished cell gives its place to the new recording.
        if slots.len() >= MAX_SLOTS
            && let Some(i) = slots.iter().position(|s| !s.state.is_active())
        {
            slots.remove(i);
        }
        let id = self.next_id();
        let cancel = self.shutdown.child_token();
        slots.push(Slot {
            id,
            channel: channel.to_owned(),
            source,
            state: SlotState::Starting,
            live: None,
            cancel: cancel.clone(),
            started: Instant::now(),
            summary,
            preview: None,
            preview_off: false,
        });
        Some((id, cancel))
    }

    fn update_slot(&self, id: u64, f: impl FnOnce(&mut Slot)) {
        if let Some(s) = lock(&self.slots).iter_mut().find(|s| s.id == id) {
            f(s);
        }
        self.repaint();
    }

    /// Starts recording a channel in a free slot.
    pub fn start_recording(self: &Arc<Self>, req: RecordRequest) -> anyhow::Result<()> {
        if lock(&self.slots).iter().any(|s| s.state.is_active() && s.channel == req.channel) {
            anyhow::bail!("{} is already being recorded", req.channel);
        }
        let (settings, opts) = req.apply(&self.settings(), self.output_dir())?;
        let (id, cancel) = self
            .add_slot(&req.channel, SlotSource::Manual, req.summary())
            .ok_or_else(|| anyhow::anyhow!("all {MAX_SLOTS} recording slots are busy"))?;
        let e = Arc::clone(self);
        let resolver: Arc<dyn StreamResolver> = Arc::new(KickResolver::new(self.http(), req.channel.clone()));
        let channel = req.channel.clone();
        self.feed(FeedKind::Recording, &channel, format!("recording started ({})", req.summary()));
        self.rt.spawn(async move {
            let recorder = Recorder::new(settings, e.http(), resolver, Arc::new(Metrics::new()));
            let live = LiveRecording::of(&recorder);
            e.update_slot(id, |s| {
                s.live = Some(live);
                s.state = SlotState::Recording;
            });
            let result = recorder.record(opts, cancel).await;
            e.finish_slot(id, &channel, result);
        });
        Ok(())
    }

    fn finish_slot(self: &Arc<Self>, id: u64, channel: &str, result: Result<RecordingReport, Error>) {
        match result {
            Ok(report) => {
                let (kind, text) = match report.status {
                    RecordingStatus::Completed => (FeedKind::Finished, format!("recording finished: {}", report.end_reason)),
                    RecordingStatus::Failed => (FeedKind::Failed, format!("recording failed: {}", report.end_reason)),
                    _ => (FeedKind::Finished, format!("recording ended ({}): {}", report.status.label(), report.end_reason)),
                };
                self.feed(kind, channel, text);
                self.update_slot(id, |s| {
                    s.state = SlotState::Finished(Box::new(report));
                    s.preview = None;
                });
                self.rescan_library();
            }
            Err(Error::Cancelled) => {
                self.update_slot(id, |s| {
                    s.state = SlotState::Failed("stopped before it started".into());
                    s.preview = None;
                });
            }
            Err(err) => {
                let msg = match &err {
                    Error::ChannelOffline(_) => "the channel is not live".to_owned(),
                    Error::ChannelNotFound(_) => "the channel does not exist".to_owned(),
                    other => other.to_string(),
                };
                self.feed(FeedKind::Failed, channel, format!("could not record: {msg}"));
                self.update_slot(id, |s| {
                    s.state = SlotState::Failed(msg);
                    s.preview = None;
                });
            }
        }
    }

    /// Stops a recording gracefully (it finishes in-flight segments).
    pub fn stop_slot(&self, id: u64) {
        if let Some(s) = lock(&self.slots).iter().find(|s| s.id == id) {
            s.cancel.cancel();
        }
    }

    /// Removes a finished cell from the grid.
    pub fn dismiss_slot(&self, id: u64) {
        lock(&self.slots).retain(|s| s.id != id || s.state.is_active());
    }

    pub fn is_watching(&self, channel: &str) -> bool {
        lock(&self.watchers).iter().any(|w| w.channel == channel)
    }

    /// Starts watching with the default request.
    pub fn start_watch(self: &Arc<Self>, channel: &str) {
        let req = RecordRequest::new(channel, &self.settings());
        self.start_watch_with(req, Duration::from_secs(60));
    }

    /// Starts a watch loop: whenever the channel goes live (and a slot is
    /// free) it records, then waits for the next broadcast.
    pub fn start_watch_with(self: &Arc<Self>, req: RecordRequest, interval: Duration) {
        let channel = req.channel.clone();
        if self.is_watching(&channel) {
            return;
        }
        let (settings, opts) = match req.apply(&self.settings(), self.output_dir()) {
            Ok(x) => x,
            Err(e) => {
                self.feed(FeedKind::Failed, &channel, format!("cannot watch: {e}"));
                return;
            }
        };
        let cancel = self.shutdown.child_token();
        let phase = Arc::new(Mutex::new(WatchView::Checking));
        lock(&self.watchers).push(Watcher {
            channel: channel.clone(),
            cancel: cancel.clone(),
            phase: Arc::clone(&phase),
        });
        set_watch_flag(self, &channel, true);
        self.feed(FeedKind::Info, &channel, "watching: records every broadcast");
        let observer = Arc::new(GuiWatchObserver {
            engine: Arc::downgrade(self),
            channel: channel.clone(),
            phase,
            summary: req.summary(),
            slot: Mutex::new(None),
        });
        let w = WatchLoop {
            settings: Arc::new(settings),
            http: self.http(),
            resolver: Arc::new(KickResolver::new(self.http(), channel.clone())),
            opts,
            interval: interval.max(kickcapture_pipeline::watch::MIN_INTERVAL),
            cancel,
            initial_delay: Duration::from_millis(300),
            observer,
        };
        let e = Arc::clone(self);
        self.rt.spawn(async move {
            w.run().await;
            lock(&e.watchers).retain(|x| x.channel != channel);
            e.repaint();
        });
    }

    /// Stops watching (a recording in progress stops too).
    pub fn stop_watch(self: &Arc<Self>, channel: &str) {
        if let Some(w) = lock(&self.watchers).iter().find(|w| w.channel == channel) {
            w.cancel.cancel();
        }
        set_watch_flag(self, channel, false);
    }
}

fn set_watch_flag(e: &Arc<Engine>, channel: &str, on: bool) {
    if let Some(c) = lock(&e.channels).iter_mut().find(|c| c.name == channel) {
        c.watch = on;
    }
    super::channels::save(e);
}

/// Puts a watch loop's recordings into slots.
struct GuiWatchObserver {
    engine: std::sync::Weak<Engine>,
    channel: String,
    phase: Arc<Mutex<WatchView>>,
    summary: String,
    slot: Mutex<Option<(u64, CancellationToken)>>,
}

impl WatchObserver for GuiWatchObserver {
    fn phase(&self, phase: WatchPhase) {
        let Some(e) = self.engine.upgrade() else { return };
        // A recording that ended without a report (it failed to start) frees its slot.
        if !matches!(phase, WatchPhase::Recording(_))
            && let Some((id, _)) = lock(&self.slot).take()
        {
            e.update_slot(id, |s| {
                s.state = SlotState::Failed("the recording could not continue; still watching".into());
                s.preview = None;
            });
        }
        let view = match phase {
            WatchPhase::Checking => WatchView::Checking,
            WatchPhase::Waiting { next_check, note } => WatchView::Waiting { next_check, note },
            WatchPhase::Stopped(why) => WatchView::Stopped(why),
            WatchPhase::Recording(live) => {
                // The loop's recording goes into a slot (reserved by can_record).
                // Bound first: a guard in the `match` head would live through the arms and deadlock the relock below.
                let reserved = lock(&self.slot).clone();
                let id = match reserved {
                    Some((id, _)) => id,
                    None => match e.add_slot(&self.channel, SlotSource::Watch, self.summary.clone()) {
                        Some(x) => {
                            let id = x.0;
                            *lock(&self.slot) = Some(x);
                            id
                        }
                        None => return,
                    },
                };
                e.update_slot(id, |s| {
                    s.live = Some(live);
                    s.state = SlotState::Recording;
                });
                e.feed(FeedKind::Recording, &self.channel, "is live: recording (watch)");
                WatchView::Recording
            }
        };
        *lock(&self.phase) = view;
        e.repaint();
    }

    fn recorded(&self, report: &RecordingReport) {
        let Some(e) = self.engine.upgrade() else { return };
        if let Some((id, _)) = lock(&self.slot).take() {
            e.finish_slot(id, &self.channel, Ok(report.clone()));
        }
    }

    fn can_record(&self) -> bool {
        self.engine.upgrade().is_some_and(|e| e.active_slots() < MAX_SLOTS)
    }
}
