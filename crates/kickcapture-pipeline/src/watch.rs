//! Watching a channel: check whether it is live, record every broadcast,
//! go back to waiting. A file that ends on a duration / size limit is
//! followed immediately by the next one, starting at the very next segment.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use kickcapture_core::{
    Error,
    config::Settings,
    http::HttpClient,
    monitor::Metrics,
    recorder::{Continuation, EndReason, RecordOptions, Recorder, RecorderView, RecordingReport, SegmentTap},
    resolver::StreamResolver,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// The shortest allowed time between two checks.
pub const MIN_INTERVAL: Duration = Duration::from_secs(10);

/// A recording in progress, as a front end sees it.
#[derive(Debug, Clone)]
pub struct LiveRecording {
    pub view: watch::Receiver<RecorderView>,
    pub metrics: Arc<Metrics>,
    pub tap: SegmentTap,
}

impl LiveRecording {
    pub fn of(recorder: &Recorder) -> Self {
        Self { view: recorder.subscribe(), metrics: Arc::clone(recorder.metrics()), tap: recorder.segment_tap() }
    }
}

/// What a watched channel is doing.
#[derive(Debug, Clone)]
pub enum WatchPhase {
    Checking,
    Waiting { next_check: Instant, note: String },
    Recording(LiveRecording),
    Stopped(String),
}

/// Receives a watch loop's progress.
pub trait WatchObserver: Send + Sync {
    fn phase(&self, phase: WatchPhase);
    /// A file is finished.
    fn recorded(&self, _report: &RecordingReport) {}
    /// Whether a recording may start now (e.g. a free slot in a front end
    /// that limits parallel recordings). When not, the loop waits and checks
    /// again.
    fn can_record(&self) -> bool {
        true
    }
}

/// One channel's watch loop.
pub struct WatchLoop {
    pub settings: Arc<Settings>,
    pub http: HttpClient,
    pub resolver: Arc<dyn StreamResolver>,
    pub opts: RecordOptions,
    pub interval: Duration,
    pub cancel: CancellationToken,
    /// Wait this long before the first check (to spread several channels).
    pub initial_delay: Duration,
    pub observer: Arc<dyn WatchObserver>,
}

impl std::fmt::Debug for WatchLoop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchLoop").field("channel", &self.resolver.channel()).field("interval", &self.interval).finish()
    }
}

/// What a channel loop does after one check / recording.
enum Next {
    Wait(String),
    Chain(Continuation),
    Stop(String),
    Cancelled,
}

impl WatchLoop {
    async fn sleep(&self, d: Duration) -> bool {
        tokio::select! {
            () = self.cancel.cancelled() => false,
            () = tokio::time::sleep(d) => true,
        }
    }

    /// Runs until cancelled (or the channel cannot be watched any more);
    /// returns the files recorded.
    pub async fn run(self) -> Vec<RecordingReport> {
        let name = self.resolver.channel().to_owned();
        let mut reports = Vec::new();
        if !self.sleep(self.initial_delay).await {
            self.observer.phase(WatchPhase::Stopped("stopped by user".into()));
            return reports;
        }
        let mut chain: Option<Continuation> = None;
        loop {
            let next = match chain.take() {
                Some(c) => self.record(Some(c), &mut reports).await,
                None => {
                    self.observer.phase(WatchPhase::Checking);
                    match self.resolver.resolve(&self.cancel).await {
                        Ok(_) if !self.observer.can_record() => Next::Wait("live, but no recording slot is free".into()),
                        Ok(_) => {
                            tracing::info!(channel = %name, "channel is live; recording");
                            self.record(None, &mut reports).await
                        }
                        Err(Error::Cancelled) => Next::Cancelled,
                        Err(Error::ChannelNotFound(_)) => {
                            tracing::error!(channel = %name, "channel does not exist; no longer watching it");
                            Next::Stop("channel does not exist".into())
                        }
                        Err(Error::ChannelOffline(_)) => Next::Wait("offline".into()),
                        Err(e) => {
                            tracing::warn!(channel = %name, error = %e, "status check failed");
                            Next::Wait("status check failed".into())
                        }
                    }
                }
            };
            match next {
                Next::Chain(c) if !self.cancel.is_cancelled() => {
                    tracing::info!(channel = %name, "starting the next file");
                    chain = Some(c);
                }
                Next::Chain(_) | Next::Cancelled => break,
                Next::Stop(why) => {
                    self.observer.phase(WatchPhase::Stopped(why));
                    return reports;
                }
                Next::Wait(note) => {
                    if self.cancel.is_cancelled() {
                        break;
                    }
                    self.observer.phase(WatchPhase::Waiting { next_check: Instant::now() + self.interval, note });
                    if !self.sleep(self.interval).await {
                        break;
                    }
                }
            }
        }
        self.observer.phase(WatchPhase::Stopped("stopped by user".into()));
        reports
    }

    async fn record(&self, continue_after: Option<Continuation>, reports: &mut Vec<RecordingReport>) -> Next {
        let name = self.resolver.channel();
        let recorder =
            Recorder::new((*self.settings).clone(), self.http.clone(), Arc::clone(&self.resolver), Arc::new(Metrics::new()));
        self.observer.phase(WatchPhase::Recording(LiveRecording::of(&recorder)));
        let opts = RecordOptions { continue_after, ..self.opts.clone() };
        match recorder.record(opts, self.cancel.clone()).await {
            Ok(report) => {
                tracing::info!(
                    channel = %name,
                    status = %report.status,
                    reason = %report.end_reason,
                    dir = %report.dir.display(),
                    "recording finished"
                );
                self.observer.recorded(&report);
                let next = match report.end_reason {
                    EndReason::LowDiskSpace => Next::Stop("low disk space".into()),
                    EndReason::DurationLimit | EndReason::SizeLimit => match report.continuation.clone() {
                        Some(c) => Next::Chain(c),
                        None => Next::Wait("previous file ended".into()),
                    },
                    _ => Next::Wait("stream ended".into()),
                };
                reports.push(report);
                next
            }
            Err(Error::Cancelled) => Next::Cancelled,
            Err(Error::DiskSpace(why)) => {
                tracing::error!(channel = %name, "not enough disk space: {why}");
                Next::Stop("low disk space".into())
            }
            Err(Error::ChannelOffline(_)) => Next::Wait("offline".into()),
            Err(e) => {
                tracing::warn!(channel = %name, error = %e, "could not record; will retry");
                Next::Wait("recording failed, retrying".into())
            }
        }
    }
}
