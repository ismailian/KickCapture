//! `kickcapture watch`: wait for channels to go live and record every
//! broadcast. Each channel runs its own independent loop (offline check ->
//! record -> back to waiting); one channel's failure never stops the others.

use std::{
    path::PathBuf,
    process::ExitCode,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use kickcapture_core::{
    Error,
    config::Settings,
    http::HttpClient,
    monitor::Metrics,
    recorder::{Continuation, EndReason, RecordOptions, Recorder, RecordingReport, RecordingStatus},
    resolver::{StreamResolver, resolver_for_input},
    util::{format_bytes, format_hms, parse_duration, secs_f64},
};
use kickcapture_youtube::{Error as YtError, PublishedVideo};
use tokio::{sync::mpsc, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{
    args::WatchArgs,
    commands::{apply_flags, exit, install_ctrl_c},
    ui::{self, ChannelPhase, ChannelState},
    youtube::AutoUpload,
};

const MIN_INTERVAL: Duration = Duration::from_secs(10);

pub async fn watch(
    settings: Settings,
    args: WatchArgs,
    show_banner: bool,
    config_path: Option<PathBuf>,
) -> Result<ExitCode> {
    let mut settings = settings;
    let opts = apply_flags(&mut settings, &args.flags)?;
    let upload = AutoUpload::prepare(&settings, config_path.as_deref(), args.flags.upload).await?;
    let interval = parse_duration(&args.interval)?;
    if interval < MIN_INTERVAL {
        bail!("--interval must be at least {}s", MIN_INTERVAL.as_secs());
    }
    let http = HttpClient::new(&settings.network)?;
    let mut resolvers: Vec<Arc<dyn StreamResolver>> = Vec::new();
    for input in &args.channels {
        let r = resolver_for_input(input, http.clone())?;
        if r.persistable_input().is_none() {
            bail!("`watch` takes Kick channels; use `record` for a direct playlist URL ({input})");
        }
        if !resolvers.iter().any(|x| x.channel() == r.channel()) {
            resolvers.push(r);
        }
    }
    if show_banner {
        ui::banner();
    }

    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());
    let settings = Arc::new(settings);
    let states: Vec<(String, Arc<Mutex<ChannelState>>)> =
        resolvers.iter().map(|r| (r.channel().to_owned(), ChannelState::new())).collect();
    let display = ui::WatchDisplay::start(states.clone());
    let (upload_tx, upload_worker) = match upload {
        Some(u) => {
            let (tx, rx) = mpsc::unbounded_channel();
            (Some(tx), Some(tokio::spawn(upload_worker(u, rx, cancel.clone()))))
        }
        None => (None, None),
    };

    let mut tasks = JoinSet::new();
    for (i, (resolver, (_, state))) in resolvers.into_iter().zip(&states).enumerate() {
        let ctx = ChannelLoop {
            settings: Arc::clone(&settings),
            http: http.clone(),
            resolver,
            opts: opts.clone(),
            interval,
            state: Arc::clone(state),
            cancel: cancel.clone(),
            // Spread the first checks so channels are not polled in a burst.
            initial_delay: Duration::from_millis(750 * i as u64),
            uploads: upload_tx.clone(),
        };
        tasks.spawn(ctx.run());
    }
    let mut reports: Vec<RecordingReport> = Vec::new();
    while let Some(res) = tasks.join_next().await {
        match res {
            Ok(mut r) => reports.append(&mut r),
            Err(e) => tracing::error!("channel task failed: {e}"),
        }
    }
    // Every channel is done: let the uploader finish its queue (it stops
    // early on Ctrl+C).
    drop(upload_tx);
    let uploads = match upload_worker {
        Some(w) => w.await.unwrap_or_default(),
        None => UploadSummary::default(),
    };
    display.finish().await;

    if reports.is_empty() {
        eprintln!("\n No recordings were made.");
        return Ok(ExitCode::from(exit::OK));
    }
    eprintln!("\n Recordings this session:");
    for r in &reports {
        eprintln!(
            "   {:<11} {}  {}  {} missing  {}",
            r.status.label(),
            format_hms(secs_f64(r.duration_secs)),
            format_bytes(r.bytes),
            r.missing,
            r.dir.display()
        );
    }
    for v in &uploads.published {
        eprintln!(" Published:     {} -> {}", v.0.display(), v.1.url);
    }
    for (dir, why) in &uploads.failed {
        eprintln!(" Not uploaded:  {} ({why})", dir.display());
    }
    if !uploads.pending.is_empty() {
        eprintln!(" Not uploaded yet (resume with `kickcapture upload <dir>`):");
        for dir in &uploads.pending {
            eprintln!("   {}", dir.display());
        }
    }
    let all_complete = reports.iter().all(|r| r.status == RecordingStatus::Completed);
    Ok(ExitCode::from(if !all_complete {
        exit::INCOMPLETE
    } else if !uploads.failed.is_empty() {
        exit::UPLOAD_FAILED
    } else {
        exit::OK
    }))
}

#[derive(Debug, Default)]
struct UploadSummary {
    published: Vec<(PathBuf, PublishedVideo)>,
    /// Recordings that cannot or could not be published, with the reason.
    failed: Vec<(PathBuf, String)>,
    /// Queued or interrupted when watching stopped.
    pending: Vec<PathBuf>,
}

/// Publishes finished recordings one at a time, in the background, so an
/// upload never delays the next capture.
async fn upload_worker(
    upload: AutoUpload,
    mut queue: mpsc::UnboundedReceiver<PathBuf>,
    cancel: CancellationToken,
) -> UploadSummary {
    let mut summary = UploadSummary::default();
    loop {
        let dir = tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            d = queue.recv() => match d {
                Some(d) => d,
                None => break,
            },
        };
        match upload.run_quiet(&dir, &cancel).await {
            Ok(videos) => {
                for v in videos {
                    tracing::info!(dir = %dir.display(), url = %v.url, "published to YouTube");
                    summary.published.push((dir.clone(), v));
                }
            }
            Err(YtError::Cancelled) => {
                summary.pending.push(dir);
                break;
            }
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "YouTube upload failed");
                summary.failed.push((dir, e.to_string()));
            }
        }
    }
    while let Ok(dir) = queue.try_recv() {
        summary.pending.push(dir);
    }
    summary
}

struct ChannelLoop {
    settings: Arc<Settings>,
    http: HttpClient,
    resolver: Arc<dyn StreamResolver>,
    opts: RecordOptions,
    interval: Duration,
    state: Arc<Mutex<ChannelState>>,
    cancel: CancellationToken,
    initial_delay: Duration,
    /// Finished recordings go here when uploads are enabled.
    uploads: Option<mpsc::UnboundedSender<PathBuf>>,
}

/// What a channel loop does after one check / recording.
enum Next {
    /// Wait for the interval, then check again.
    Wait(String),
    /// Start the next file immediately, right after this segment.
    Chain(Continuation),
    /// Stop watching this channel.
    Stop(String),
    Cancelled,
}

impl ChannelLoop {
    fn set(&self, phase: ChannelPhase) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).phase = phase;
    }

    async fn sleep(&self, d: Duration) -> bool {
        tokio::select! {
            () = self.cancel.cancelled() => false,
            () = tokio::time::sleep(d) => true,
        }
    }

    async fn run(self) -> Vec<RecordingReport> {
        let name = self.resolver.channel().to_owned();
        let mut reports = Vec::new();
        if !self.sleep(self.initial_delay).await {
            return reports;
        }
        let mut chain: Option<Continuation> = None;
        loop {
            let next = match chain.take() {
                // A file just ended on a size/duration limit while the
                // broadcast continues: start the next one right away.
                Some(c) => self.record(Some(c), &mut reports).await,
                None => {
                    self.set(ChannelPhase::Checking);
                    match self.resolver.resolve(&self.cancel).await {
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
                    self.set(ChannelPhase::Stopped(why));
                    return reports;
                }
                Next::Wait(note) => {
                    if self.cancel.is_cancelled() {
                        break;
                    }
                    self.set(ChannelPhase::Waiting { next_check: Instant::now() + self.interval, note });
                    if !self.sleep(self.interval).await {
                        break;
                    }
                }
            }
        }
        self.set(ChannelPhase::Stopped("stopped by user".into()));
        reports
    }

    /// Records one file and decides what comes next.
    async fn record(&self, continue_after: Option<Continuation>, reports: &mut Vec<RecordingReport>) -> Next {
        let name = self.resolver.channel();
        let metrics = Arc::new(Metrics::new());
        let recorder =
            Recorder::new((*self.settings).clone(), self.http.clone(), Arc::clone(&self.resolver), Arc::clone(&metrics));
        self.set(ChannelPhase::Recording { view: recorder.subscribe(), metrics });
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
                self.state.lock().unwrap_or_else(|p| p.into_inner()).recordings += 1;
                let next = match report.end_reason {
                    EndReason::LowDiskSpace => Next::Stop("low disk space".into()),
                    EndReason::DurationLimit | EndReason::SizeLimit => match report.continuation.clone() {
                        Some(c) => Next::Chain(c),
                        None => Next::Wait("previous file ended".into()),
                    },
                    _ => Next::Wait("stream ended".into()),
                };
                if let Some(tx) = &self.uploads
                    && report.status != RecordingStatus::Failed
                {
                    let _ = tx.send(report.dir.clone());
                }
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
