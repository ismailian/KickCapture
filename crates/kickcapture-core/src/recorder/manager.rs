//! The recording coordinator.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::{Local, Utc};
use tokio::{
    sync::{Notify, Semaphore, broadcast, mpsc, watch},
    task::{JoinError, JoinSet},
};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{
    EndReason, RecordingStatus,
    poller::{PollEvent, Poller},
};
use crate::{
    Error, Result,
    assembler::{self, AssemblyReport, LiveWriter},
    config::{ContainerPreference, Settings},
    downloader::{DownloadRequest, DownloadedFile, MediaKind, SegmentDownloader, retry::RetryPolicy},
    error::Disposition,
    hls::{InitSection, MediaPlaylist, MediaType, parse_media_playlist},
    http::HttpClient,
    kick::chat,
    monitor::{Metrics, unix_ms},
    recovery::RecoveredSession,
    resolver::{ResolvedStream, StreamResolver},
    segments::{Action, SegmentJob, SegmentKey, SegmentTracker},
    storage::{
        InitRecord, Journal, JournalEntry, Manifest, MissingRecord, OutputRecord, RecordingLayout, SegmentRecord,
        SessionInfo, SourceInfo,
    },
    stream::{QualityInfo, StreamQuality, select_quality},
    util::write_atomic,
};

#[derive(Debug, Clone)]
pub struct RecordOptions {
    /// Quality selector (`best`, `worst`, name, or preference list).
    pub quality: String,
    pub output_dir: PathBuf,
    /// Stop after this much *media* has been captured.
    pub max_duration: Option<Duration>,
    /// Stop once this many bytes have been recorded.
    pub max_size: Option<u64>,
    /// Assemble the final recording when capture ends.
    pub assemble: bool,
    /// Continue right after a previous recording of the same stream (used
    /// by `watch` to split a long broadcast into back-to-back files).
    pub continue_after: Option<Continuation>,
}

/// Where a recording stopped, so the next one can start at the very next
/// segment of the same broadcast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Continuation {
    pub stream_id: Option<String>,
    pub sequence: u64,
}

/// Live, UI-facing view of the recorder (published through a `watch`).
#[derive(Debug, Clone, Default)]
pub struct RecorderView {
    pub status: Option<RecordingStatus>,
    pub channel: String,
    pub title: Option<String>,
    pub quality: Option<QualityInfo>,
    pub quality_label: Option<String>,
    pub media_type: Option<MediaType>,
    pub dir: Option<PathBuf>,
    pub note: Option<String>,
}

/// A recorded media segment, as it goes into the recording: for live
/// previews. Sent in segment order while live assembly runs.
#[derive(Debug, Clone)]
pub struct MediaSegment {
    pub key: (u32, u64),
    pub duration: f64,
    pub media_type: MediaType,
    /// The segment's bytes (read back from the file just written; no extra
    /// network traffic).
    pub data: bytes::Bytes,
}

/// Where live previews subscribe to a recorder's segments.
#[derive(Debug, Clone)]
pub struct SegmentTap(broadcast::Sender<Arc<MediaSegment>>);

impl SegmentTap {
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<MediaSegment>> {
        self.0.subscribe()
    }
}

/// Segments buffered per preview subscriber before the oldest are dropped.
const SEGMENT_TAP_CAPACITY: usize = 8;

#[derive(Debug, Clone)]
pub struct RecordingReport {
    pub dir: PathBuf,
    pub status: RecordingStatus,
    pub end_reason: EndReason,
    pub segments: u64,
    pub missing: u64,
    pub bytes: u64,
    pub duration_secs: f64,
    pub gaps: Vec<(u32, u64, u64)>,
    pub outputs: Vec<OutputRecord>,
    pub warnings: Vec<String>,
    /// Set when this recording can be continued seamlessly by another.
    pub continuation: Option<Continuation>,
}

pub struct Recorder {
    settings: Arc<Settings>,
    http: HttpClient,
    resolver: Arc<dyn StreamResolver>,
    metrics: Arc<Metrics>,
    view: watch::Sender<RecorderView>,
    segments: broadcast::Sender<std::sync::Arc<MediaSegment>>,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recorder").field("resolver", &self.resolver).finish_non_exhaustive()
    }
}

/// Probe result: the selected rendition and its first media playlist.
struct Connected {
    resolved: ResolvedStream,
    quality: StreamQuality,
    playlist: MediaPlaylist,
    media_type: MediaType,
}

impl Recorder {
    pub fn new(settings: Settings, http: HttpClient, resolver: Arc<dyn StreamResolver>, metrics: Arc<Metrics>) -> Self {
        let channel = resolver.channel().to_owned();
        let (view, _) = watch::channel(RecorderView { channel, ..Default::default() });
        let (segments, _) = broadcast::channel(SEGMENT_TAP_CAPACITY);
        Self { settings: Arc::new(settings), http, resolver, metrics, view, segments }
    }

    pub fn subscribe(&self) -> watch::Receiver<RecorderView> {
        self.view.subscribe()
    }

    /// Recorded segments as they are committed, for live previews. Costs
    /// nothing while nobody subscribes; a slow subscriber loses the oldest.
    pub fn subscribe_segments(&self) -> broadcast::Receiver<Arc<MediaSegment>> {
        self.segments.subscribe()
    }

    /// A handle to subscribe to the segments later (holding it costs
    /// nothing; segments are only read once someone subscribes).
    pub fn segment_tap(&self) -> SegmentTap {
        SegmentTap(self.segments.clone())
    }

    /// Sends the segment in `path` to preview subscribers, if any.
    async fn tap(&self, key: (u32, u64), duration: f64, media_type: MediaType, path: &std::path::Path) {
        if self.segments.receiver_count() == 0 {
            return;
        }
        match tokio::fs::read(path).await {
            Ok(data) => {
                let _ = self.segments.send(Arc::new(MediaSegment { key, duration, media_type, data: data.into() }));
            }
            Err(e) => tracing::debug!(error = %e, "preview tap: segment unreadable"),
        }
    }

    pub fn metrics(&self) -> &Arc<Metrics> {
        &self.metrics
    }

    fn set_status(&self, status: RecordingStatus, note: Option<String>) {
        self.view.send_modify(|v| {
            if let Some(prev) = v.status
                && !prev.can_transition_to(status)
            {
                tracing::debug!(%prev, %status, "unusual status transition");
            }
            v.status = Some(status);
            v.note = note;
        });
    }

    /// Resolves, selects a quality and fetches the first media playlist.
    async fn connect(&self, quality_spec: &str, cancel: &CancellationToken) -> Result<Connected> {
        self.set_status(RecordingStatus::Resolving, None);
        tracing::info!(channel = %self.resolver.channel(), "resolving stream");
        let resolved = self.resolver.resolve(cancel).await?;
        let quality = select_quality(&resolved.available_qualities, quality_spec)?.clone();
        tracing::info!(quality = %quality.name, "selected quality");
        self.set_status(RecordingStatus::Connecting, None);
        let policy = RetryPolicy { max_retries: 3, ..RetryPolicy::from_settings(&self.settings) };
        let (playlist, final_url) = self
            .http
            .fetch_parsed(&quality.playlist_url, &resolved.headers, &policy, cancel, parse_media_playlist)
            .await?;
        if playlist.is_encrypted() {
            return Err(Error::Unsupported("encrypted segments (EXT-X-KEY) are not supported".into()));
        }
        for s in playlist.segments.iter().take(1) {
            self.http.check_url(&s.uri, Some(&final_url))?;
        }
        let media_type = playlist.media_type();
        match (self.settings.recording.container, media_type) {
            (ContainerPreference::Ts, MediaType::Fmp4) => {
                return Err(Error::Unsupported("source is fragmented MP4 but container = \"ts\" was requested".into()));
            }
            (ContainerPreference::Mp4, MediaType::Mpegts) => {
                return Err(Error::Unsupported("source is MPEG-TS but container = \"mp4\" was requested".into()));
            }
            _ => {}
        }
        self.view.send_modify(|v| {
            v.title.clone_from(&resolved.title);
            v.quality = Some(quality.info());
            v.quality_label = Some(quality.describe());
            v.media_type = Some(media_type);
        });
        Ok(Connected { resolved, quality, playlist, media_type })
    }

    fn session_info(&self, layout: &RecordingLayout, c: &Connected, epoch: u32, resumed: bool) -> SessionInfo {
        SessionInfo {
            recording_id: layout.recording_id(),
            channel: c.resolved.channel.clone(),
            title: c.resolved.title.clone(),
            category: c.resolved.category.clone(),
            stream_id: c.resolved.stream_id.clone(),
            started_at: Utc::now(),
            quality: c.quality.info(),
            media_type: c.media_type,
            source: SourceInfo {
                kind: if self.resolver.persistable_input().is_some() { "kick".into() } else { "hls".into() },
                input: self.resolver.persistable_input(),
            },
            epoch,
            resumed,
            tool_version: crate::VERSION.to_owned(),
        }
    }

    /// Starts a brand-new recording.
    pub async fn record(&self, opts: RecordOptions, cancel: CancellationToken) -> Result<RecordingReport> {
        self.set_status(RecordingStatus::Initializing, None);
        let min_free = self.settings.storage.min_free_bytes()?;
        crate::util::ensure_free_space(&opts.output_dir, min_free)?;
        let connected = self.connect(&opts.quality, &cancel).await?;
        let channel = connected.resolved.channel.clone();
        let out = opts.output_dir.clone();
        let layout = tokio::task::spawn_blocking(move || RecordingLayout::create_new(&out, &channel, Local::now()))
            .await
            .map_err(|e| Error::Manifest(e.to_string()))??;
        let journal = Journal::open(&layout.journal_path())?;
        let tracker = SegmentTracker::new(
            0,
            self.settings.recording.low_latency,
            Duration::from_secs(self.settings.recording.missing_recovery_window_seconds),
        );
        let mut tracker = tracker;
        let continuation = opts.continue_after.as_ref().filter(|c| {
            c.stream_id == connected.resolved.stream_id
                && connected.playlist.last_sequence().is_some_and(|last| last >= c.sequence)
        });
        if let Some(c) = continuation {
            tracing::info!(after = c.sequence, "continuing directly after the previous recording");
            tracker.continue_after(c.sequence);
        } else if let Some(n) = self.settings.recording.live_edge {
            tracker.set_live_edge(n);
        }
        let session = self.session_info(&layout, &connected, 0, false);
        self.run_capture(layout, journal, Manifest::default(), tracker, session, connected, opts, cancel).await
    }

    /// Continues an interrupted recording in its existing directory. Already
    /// recorded segments are never downloaded again.
    pub async fn resume(
        &self,
        recovered: RecoveredSession,
        opts: RecordOptions,
        cancel: CancellationToken,
    ) -> Result<RecordingReport> {
        self.set_status(RecordingStatus::Initializing, Some("resuming".into()));
        let RecoveredSession { layout, manifest, .. } = recovered;
        crate::util::ensure_free_space(layout.root(), self.settings.storage.min_free_bytes()?)?;
        let connected = self.connect(&opts.quality, &cancel).await?;
        if manifest.media_type.is_some_and(|m| m != connected.media_type) {
            return Err(Error::Unsupported("the stream's container changed; cannot resume into this recording".into()));
        }
        let journal = Journal::open(&layout.journal_path())?;
        let mut epoch = manifest.current_epoch;
        let new_broadcast = matches!(
            (&manifest.stream_id, &connected.resolved.stream_id),
            (Some(a), Some(b)) if a != b
        );
        let went_back = manifest
            .last_media_sequence
            .zip(connected.playlist.last_sequence())
            .is_some_and(|(prev, now)| now + 1 < prev);
        if new_broadcast || went_back {
            epoch += 1;
        }
        let mut tracker = SegmentTracker::new(
            epoch,
            self.settings.recording.low_latency,
            Duration::from_secs(self.settings.recording.missing_recovery_window_seconds),
        );
        let highest = if epoch == manifest.current_epoch { manifest.last_media_sequence } else { None };
        // A segment journaled as missing gets another chance when it is still
        // listed by the source (e.g. it was lost to a local disk error, or
        // the previous session stopped before retrying it). That is only
        // possible in the same epoch and past what the live output already
        // contains, since appends are strictly in key order.
        let appended_to = manifest.live_output.as_ref().and_then(|l| l.last);
        let retryable = |k: (u32, u64)| k.0 == epoch && appended_to.is_none_or(|last| k > last);
        let given_up = manifest.missing_segments.iter().map(|m| (m.epoch, m.sequence)).filter(|&k| !retryable(k));
        tracker.seed(
            manifest.segments.iter().map(|s| (s.epoch, s.sequence)).chain(given_up),
            highest,
            manifest.inits.iter().map(|i| i.id.clone()),
        );
        let session = self.session_info(&layout, &connected, epoch, true);
        if epoch != manifest.current_epoch {
            let reason = if new_broadcast { "new broadcast after resume" } else { "sequence reset after resume" };
            journal.append(&JournalEntry::Epoch { epoch, reason: reason.into() }, true).await?;
        }
        self.run_capture(layout, journal, manifest, tracker, session, connected, opts, cancel).await
    }

    /// Assembles an existing recording without contacting the source.
    pub async fn finalize_offline(
        settings: &Settings,
        recovered: RecoveredSession,
        reason: EndReason,
    ) -> Result<RecordingReport> {
        let RecoveredSession { layout, manifest, .. } = recovered;
        let journal = Journal::open(&layout.journal_path())?;
        let cap = Finalizer { layout, journal, manifest, warnings: Vec::new(), metrics: None };
        cap.finish(settings, reason, true, Vec::new()).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_capture(
        &self,
        layout: RecordingLayout,
        journal: Journal,
        mut manifest: Manifest,
        tracker: SegmentTracker,
        session: SessionInfo,
        connected: Connected,
        opts: RecordOptions,
        cancel: CancellationToken,
    ) -> Result<RecordingReport> {
        let entry = JournalEntry::Session(session);
        journal.append(&entry, true).await?;
        manifest.apply(entry);
        self.view.send_modify(|v| v.dir = Some(layout.root().to_path_buf()));

        let settings = &self.settings;
        let downloader = SegmentDownloader::new(
            self.http.clone(),
            connected.resolved.headers.clone(),
            RetryPolicy::from_settings(settings),
            settings.network.max_segment_bytes,
            settings.storage.fsync_segments,
            Arc::clone(&self.metrics),
        );
        let mut tracker = tracker;
        if let Some(limit) = opts.max_duration {
            // On resume, the already recorded media counts towards the limit.
            let already = manifest.total_duration_seconds;
            tracker.set_duration_budget((limit.as_secs_f64() - already).max(0.0));
        }
        let live = if settings.storage.live_assembly
            && opts.assemble
            && connected.media_type == MediaType::Mpegts
            && (manifest.live_output.is_some() || manifest.segments.is_empty())
        {
            let path = layout.root().join(RecordingLayout::output_name(MediaType::Mpegts, 1));
            let end = manifest.live_output.as_ref().map_or(0, |l| l.end);
            let fsync = settings.storage.fsync_segments;
            match tokio::task::spawn_blocking(move || LiveWriter::open(&path, end, fsync)).await {
                Ok(Ok(writer)) => Some(LiveState {
                    writer: Arc::new(std::sync::Mutex::new(writer)),
                    queue: manifest.unappended().map(|s| ((s.epoch, s.sequence), s.filename.clone())).collect(),
                    durations: std::collections::HashMap::new(),
                }),
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "live assembly disabled; the recording will be assembled at the end");
                    None
                }
                Err(e) => return Err(Error::Assembly(e.to_string())),
            }
        } else {
            None
        };
        let mut cap = Capture {
            rec: self,
            live,
            fin: Finalizer { layout, journal, manifest, warnings: Vec::new(), metrics: Some(Arc::clone(&self.metrics)) },
            tracker,
            downloader,
            media_type: connected.media_type,
            jobs: JoinSet::new(),
            sem: Arc::new(Semaphore::new(settings.recording.segment_concurrency)),
            dl_cancel: CancellationToken::new(),
            reauth: Arc::new(Notify::new()),
            opts,
            started: Instant::now(),
            last_snapshot: Instant::now(),
            last_space_check: Instant::now(),
            min_free: settings.storage.min_free_bytes()?,
        };
        cap.status(RecordingStatus::Recording, None).await?;
        tracing::info!(dir = %cap.fin.layout.root().display(), "recording started");

        let (tx, rx) = mpsc::channel(16);
        let poll_cancel = cancel.child_token();
        let poller = Poller {
            http: self.http.clone(),
            resolver: Arc::clone(&self.resolver),
            quality: connected.quality.name.clone(),
            media_url: connected.quality.playlist_url.clone(),
            headers: connected.resolved.headers.clone(),
            stream_id: connected.resolved.stream_id.clone(),
            tx,
            reauth: Arc::clone(&cap.reauth),
            cancel: poll_cancel.clone(),
            metrics: Arc::clone(&self.metrics),
            offline_grace: Duration::from_secs(settings.recording.offline_grace_seconds),
        };
        let poll_handle = tokio::spawn(poller.run());
        // Chat is best effort and independent: it never affects the capture.
        let chat_cancel = CancellationToken::new();
        let chat_handle = match self.resolver.chat_source() {
            Some(source) if settings.recording.capture_chat => Some(tokio::spawn(chat::capture_chat(
                self.http.clone(),
                source,
                cap.fin.layout.root().join(chat::CHAT_FILE),
                Arc::clone(&self.metrics),
                chat_cancel.clone(),
            ))),
            _ => None,
        };

        let end = cap.event_loop(connected.playlist, rx, &cancel).await;
        poll_cancel.cancel();
        let _ = poll_handle.await;
        tracing::info!(reason = %end, "capture stopping");
        // A disk failure while draining outranks the original reason: the
        // recording did not end cleanly and must not be reported as such.
        let end = match cap.drain(&end).await {
            Some(fatal) => fatal,
            None => end,
        };
        chat_cancel.cancel();
        if let Some(h) = chat_handle {
            let _ = tokio::time::timeout(Duration::from_secs(5), h).await;
        }
        let assemble = cap.opts.assemble;
        let leftovers = cap.tracker.finish();
        if let Err(e) = cap.flush_live(true).await {
            tracing::warn!(error = %e, "could not complete the live output; it will be finished during finalization");
        }
        let Capture { fin, live, .. } = cap;
        drop(live);
        self.set_status(RecordingStatus::Finalizing, None);
        let report = fin.finish(settings, end, assemble, leftovers).await?;
        self.set_status(report.status, Some(report.end_reason.to_string()));
        Ok(report)
    }
}

enum Task {
    Segment(SegmentJob),
    Prefetch(Url),
    Init(InitSection),
}

type TaskOutput = (Task, Result<DownloadedFile>);

/// Live assembly: recorded segments waiting for every earlier segment to
/// settle before they are appended, in key order.
struct LiveState {
    writer: Arc<std::sync::Mutex<LiveWriter>>,
    queue: std::collections::BTreeMap<SegmentKey, String>,
    /// Durations of queued segments (for the preview tap).
    durations: std::collections::HashMap<SegmentKey, f64>,
}

struct Capture<'a> {
    rec: &'a Recorder,
    live: Option<LiveState>,
    fin: Finalizer,
    tracker: SegmentTracker,
    downloader: SegmentDownloader,
    media_type: MediaType,
    jobs: JoinSet<TaskOutput>,
    sem: Arc<Semaphore>,
    dl_cancel: CancellationToken,
    reauth: Arc<Notify>,
    opts: RecordOptions,
    started: Instant,
    last_snapshot: Instant,
    last_space_check: Instant,
    min_free: u64,
}

const SNAPSHOT_EVERY: Duration = Duration::from_secs(30);
const SPACE_CHECK_EVERY: Duration = Duration::from_secs(10);
/// Headroom beyond the recording's own size required to assemble it.
const ASSEMBLY_MARGIN: u64 = 64 * 1024 * 1024;

impl Capture<'_> {
    async fn status(&mut self, status: RecordingStatus, note: Option<String>) -> Result<()> {
        self.rec.set_status(status, note.clone());
        self.fin.journal_entry(JournalEntry::Status { status, at: Utc::now(), reason: note }, false).await
    }

    async fn event_loop(
        &mut self,
        first: MediaPlaylist,
        mut rx: mpsc::Receiver<PollEvent>,
        cancel: &CancellationToken,
    ) -> EndReason {
        if let Some(end) = self.on_playlist(first).await {
            return end;
        }
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let end = tokio::select! {
                biased;
                () = cancel.cancelled() => Some(EndReason::UserStop),
                Some(res) = self.jobs.join_next(), if !self.jobs.is_empty() => self.on_task(res).await,
                ev = rx.recv() => match ev {
                    Some(ev) => self.on_poll(ev).await,
                    None => Some(EndReason::Fatal("playlist poller stopped unexpectedly".into())),
                },
                _ = tick.tick() => self.on_tick().await,
            };
            if let Some(end) = end {
                return end;
            }
        }
    }

    async fn on_poll(&mut self, ev: PollEvent) -> Option<EndReason> {
        match ev {
            PollEvent::Playlist(pl) => self.on_playlist(pl).await,
            PollEvent::NewStream { stream_id } => {
                tracing::warn!(?stream_id, "a new broadcast started; continuing in a new epoch");
                let mut actions = Vec::new();
                self.tracker.new_epoch("new broadcast", &mut actions);
                self.apply(actions).await.err().map(fatal)
            }
            PollEvent::Headers(h) => {
                self.downloader.set_headers(h);
                None
            }
            PollEvent::Recovering(why) => self.status(RecordingStatus::Recovering, Some(why)).await.err().map(fatal),
            PollEvent::Healthy => self.status(RecordingStatus::Recording, None).await.err().map(fatal),
            PollEvent::Ended(r) => Some(r),
            PollEvent::Failed(e) => Some(fatal(e)),
        }
    }

    async fn on_playlist(&mut self, pl: MediaPlaylist) -> Option<EndReason> {
        if pl.is_encrypted() {
            return Some(fatal(Error::Unsupported("stream switched to encrypted segments".into())));
        }
        if !pl.segments.is_empty() && pl.media_type() != self.media_type {
            return Some(fatal(Error::Unsupported("stream changed container mid-recording".into())));
        }
        if let Some(seq) = pl.last_sequence() {
            self.rec.metrics.current_sequence.store(seq, std::sync::atomic::Ordering::Relaxed);
        }
        let was_stopped = self.tracker.is_scheduling_stopped();
        let actions = self.tracker.ingest(&pl, Instant::now());
        if let Err(e) = self.apply(actions).await {
            return Some(fatal(e));
        }
        if !was_stopped && self.tracker.is_scheduling_stopped() {
            tracing::info!("duration limit reached; finishing in-flight segments");
        }
        if let Err(e) = self.flush_live(false).await {
            return Some(fatal(e));
        }
        self.check_done()
    }

    fn check_done(&self) -> Option<EndReason> {
        (self.opts.max_duration.is_some() && self.tracker.is_scheduling_stopped() && self.jobs.is_empty())
            .then_some(EndReason::DurationLimit)
    }

    async fn on_tick(&mut self) -> Option<EndReason> {
        if let Some(limit) = self.opts.max_duration
            && self.started.elapsed() > limit + Duration::from_secs(120)
        {
            return Some(EndReason::DurationLimit);
        }
        if self.min_free > 0 && self.last_space_check.elapsed() >= SPACE_CHECK_EVERY {
            self.last_space_check = Instant::now();
            if let Err(e) = crate::util::ensure_free_space(self.fin.layout.root(), self.min_free) {
                tracing::error!("{e}; stopping the recording to keep what was captured");
                return Some(EndReason::LowDiskSpace);
            }
        }
        if self.last_snapshot.elapsed() >= SNAPSHOT_EVERY {
            self.last_snapshot = Instant::now();
            if let Err(e) = self.fin.snapshot().await {
                tracing::warn!(error = %e, "manifest snapshot failed");
            }
        }
        self.check_done()
    }

    async fn on_task(&mut self, res: std::result::Result<TaskOutput, JoinError>) -> Option<EndReason> {
        let (task, result) = match res {
            Ok(v) => v,
            Err(e) if e.is_cancelled() => return None,
            Err(e) => return Some(EndReason::Fatal(format!("download task panicked: {e}"))),
        };
        let outcome = match (task, result) {
            (Task::Segment(job), Ok(file)) => self.commit(job, file).await,
            (Task::Segment(job), Err(e)) => self.segment_failed(job, e),
            (Task::Prefetch(uri), result) => {
                if let Err(e) = &result {
                    tracing::debug!(error = %e, "prefetch download failed");
                }
                let actions = self.tracker.prefetch_done(&uri, result.ok());
                self.apply(actions).await
            }
            (Task::Init(init), Ok(file)) => {
                let id = init.id();
                self.tracker.init_done(id.clone(), true);
                let filename = RecordingLayout::init_name(&id);
                self.fin
                    .journal_entry(
                        JournalEntry::Init(InitRecord { id, filename, size: file.size, checksum: file.checksum }),
                        self.rec.settings.storage.fsync_segments,
                    )
                    .await
            }
            (Task::Init(init), Err(e)) => {
                tracing::warn!(error = %e, "initialization section download failed");
                self.tracker.init_done(init.id(), false);
                fatal_if_disk(e)
            }
        };
        if let Err(e) = outcome {
            return Some(fatal(e));
        }
        if let Err(e) = self.flush_live(false).await {
            return Some(fatal(e));
        }
        if let Some(max) = self.opts.max_size
            && self.fin.manifest.total_bytes >= max
        {
            return Some(EndReason::SizeLimit);
        }
        self.check_done()
    }

    fn segment_failed(&mut self, job: SegmentJob, e: Error) -> Result<()> {
        if matches!(e, Error::Cancelled) {
            return Ok(());
        }
        Metrics::add(&self.rec.metrics.segments_failed, 1);
        tracing::warn!(epoch = job.epoch, sequence = job.sequence, error = %e, "segment download failed");
        if e.disposition() == Disposition::Reauthorize {
            self.reauth.notify_one();
        }
        self.tracker.mark_failed(job.key(), Instant::now());
        fatal_if_disk(e)
    }

    /// Appends every recorded segment whose predecessors are all settled
    /// (or everything, at the end). Journals each append; deletes the
    /// segment file afterwards when segments are not preserved.
    async fn flush_live(&mut self, all: bool) -> Result<()> {
        let limit = if all { None } else { self.tracker.lowest_pending() };
        let Some(live) = self.live.as_mut() else { return Ok(()) };
        let mut batch = Vec::new();
        while let Some(entry) = live.queue.first_entry() {
            if limit.is_some_and(|l| *entry.key() >= l) {
                break;
            }
            batch.push(entry.remove_entry());
        }
        if batch.is_empty() {
            return Ok(());
        }
        let writer = Arc::clone(&live.writer);
        let durations: Vec<f64> = batch.iter().map(|(k, _)| live.durations.remove(k).unwrap_or(0.0)).collect();
        let preserve = self.rec.settings.storage.preserve_segments;
        let fsync = self.rec.settings.storage.fsync_segments;
        for (((epoch, sequence), name), duration) in batch.into_iter().zip(durations) {
            let path = self.fin.layout.segment_path(&name);
            let w = Arc::clone(&writer);
            let p = path.clone();
            let end = tokio::task::spawn_blocking(move || w.lock().unwrap_or_else(|e| e.into_inner()).append(&p))
                .await
                .map_err(|e| Error::Assembly(e.to_string()))??;
            self.fin.journal_entry(JournalEntry::Appended { epoch, sequence, end }, fsync).await?;
            // In order, before the file may be deleted.
            self.rec.tap((epoch, sequence), duration, self.media_type, &path).await;
            if !preserve {
                let _ = tokio::fs::remove_file(&path).await;
            }
        }
        Ok(())
    }

    async fn commit(&mut self, job: SegmentJob, file: DownloadedFile) -> Result<()> {
        let key = job.key();
        let filename = RecordingLayout::segment_name(job.epoch, job.sequence, self.media_type.segment_extension());
        let record = SegmentRecord {
            epoch: job.epoch,
            sequence: job.sequence,
            filename,
            duration: job.duration,
            size: file.size,
            checksum: file.checksum,
            status: "verified".into(),
            discontinuity: job.discontinuity,
            init: job.init.as_ref().map(InitSection::id),
            program_date_time: job.program_date_time,
        };
        let filename = record.filename.clone();
        self.fin.journal_entry(JournalEntry::Segment(record), self.rec.settings.storage.fsync_segments).await?;
        self.tracker.mark_verified(key);
        match self.live.as_mut() {
            Some(live) => {
                live.queue.insert(key, filename);
                live.durations.insert(key, job.duration);
            }
            // No live assembly: previews get segments as they arrive.
            None => self.rec.tap(key, job.duration, self.media_type, &file.path).await,
        }
        let m = &self.rec.metrics;
        Metrics::add(&m.recorded_bytes, file.size);
        Metrics::add(&m.recorded_ms, (job.duration * 1000.0) as u64);
        Metrics::add(&m.segments_downloaded, 1);
        m.last_segment_unix_ms.store(unix_ms(), std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    fn kind_for(&self, uri: &Url) -> MediaKind {
        match self.media_type {
            MediaType::Fmp4 => MediaKind::Fmp4Fragment,
            MediaType::Mpegts => {
                let p = uri.path().to_ascii_lowercase();
                if [".aac", ".mp3", ".ac3", ".ec3", ".vtt", ".webvtt"].iter().any(|e| p.ends_with(e)) {
                    MediaKind::Other
                } else {
                    MediaKind::MpegTs
                }
            }
        }
    }

    fn spawn(&mut self, task: Task, req: DownloadRequest) {
        let dl = self.downloader.clone();
        let sem = Arc::clone(&self.sem);
        let cancel = self.dl_cancel.clone();
        self.jobs.spawn(async move {
            let result = match sem.acquire_owned().await {
                Ok(_permit) => dl.download(&req, &cancel).await,
                Err(_) => Err(Error::Cancelled),
            };
            (task, result)
        });
    }

    async fn apply(&mut self, actions: Vec<Action>) -> Result<()> {
        let ext = self.media_type.segment_extension();
        for action in actions {
            match action {
                Action::Download(job) => {
                    self.rec.http.check_url(&job.uri, None)?;
                    let req = DownloadRequest {
                        dest: self.fin.layout.segment_path(&RecordingLayout::segment_name(job.epoch, job.sequence, ext)),
                        url: job.uri.clone(),
                        byte_range: job.byte_range,
                        kind: self.kind_for(&job.uri),
                    };
                    self.spawn(Task::Segment(job), req);
                }
                Action::DownloadInit(init) => {
                    self.rec.http.check_url(&init.uri, None)?;
                    let req = DownloadRequest {
                        dest: self.fin.layout.segment_path(&RecordingLayout::init_name(&init.id())),
                        url: init.uri.clone(),
                        byte_range: init.byte_range,
                        kind: MediaKind::Fmp4Init,
                    };
                    self.spawn(Task::Init(init), req);
                }
                Action::DownloadPrefetch(uri) => {
                    self.rec.http.check_url(&uri, None)?;
                    let req = DownloadRequest {
                        dest: self.fin.layout.segment_path(&RecordingLayout::prefetch_name(&uri, ext)),
                        kind: self.kind_for(&uri),
                        url: uri.clone(),
                        byte_range: None,
                    };
                    self.spawn(Task::Prefetch(uri), req);
                }
                Action::AdoptPrefetch { job, file } => {
                    let dest = self.fin.layout.segment_path(&RecordingLayout::segment_name(job.epoch, job.sequence, ext));
                    tokio::fs::rename(&file.path, &dest)
                        .await
                        .map_err(|e| Error::io(format!("committing prefetched segment {}", dest.display()), e))?;
                    self.commit(job, DownloadedFile { path: dest, ..file }).await?;
                }
                Action::DiscardFile(path) => {
                    let _ = tokio::fs::remove_file(path).await;
                }
                Action::Missing { epoch, sequence, reason } => {
                    tracing::warn!(epoch, sequence, %reason, "segment missing");
                    Metrics::add(&self.rec.metrics.segments_missing, 1);
                    self.fin
                        .journal_entry(
                            JournalEntry::Missing(MissingRecord { epoch, sequence, reason, detected_at: Utc::now() }),
                            false,
                        )
                        .await?;
                }
                Action::NewEpoch { epoch, reason } => {
                    self.fin.journal_entry(JournalEntry::Epoch { epoch, reason }, true).await?;
                }
            }
        }
        Ok(())
    }

    /// Lets in-flight downloads finish within a grace period. Returns the
    /// first fatal error hit while draining, if any.
    async fn drain(&mut self, end: &EndReason) -> Option<EndReason> {
        self.tracker.stop_scheduling();
        if let Err(e) = self.status(RecordingStatus::Stopping, Some(end.to_string())).await {
            tracing::warn!(error = %e, "could not journal status");
        }
        let rs = &self.rec.settings.recording;
        let grace = match end {
            EndReason::UserStop | EndReason::SizeLimit | EndReason::LowDiskSpace => {
                Duration::from_secs(rs.shutdown_grace_seconds)
            }
            EndReason::Fatal(_) => Duration::from_secs(5),
            _ => Duration::from_secs(rs.shutdown_grace_seconds.max(120)),
        };
        let deadline = tokio::time::Instant::now() + grace;
        let mut failure = None;
        while !self.jobs.is_empty() {
            tokio::select! {
                biased;
                Some(res) = self.jobs.join_next() => {
                    if let Some(EndReason::Fatal(e)) = self.on_task(res).await {
                        tracing::error!("{e}");
                        failure.get_or_insert(EndReason::Fatal(e));
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    tracing::warn!(pending = self.jobs.len(), "shutdown grace expired; abandoning in-flight downloads");
                    self.dl_cancel.cancel();
                    self.jobs.shutdown().await;
                    break;
                }
            }
        }
        failure
    }
}

fn fatal(e: Error) -> EndReason {
    EndReason::Fatal(e.to_string())
}

/// Disk errors end the recording (nothing can be stored); network errors
/// are left to the playlist-driven retry logic.
fn fatal_if_disk(e: Error) -> Result<()> {
    match e {
        Error::Io { .. } => Err(e),
        _ => Ok(()),
    }
}

/// Owns the persistent side of a recording: journal, manifest, outputs.
struct Finalizer {
    layout: RecordingLayout,
    journal: Journal,
    manifest: Manifest,
    warnings: Vec<String>,
    metrics: Option<Arc<Metrics>>,
}

impl Finalizer {
    async fn journal_entry(&mut self, entry: JournalEntry, sync: bool) -> Result<()> {
        self.journal.append(&entry, sync).await?;
        self.manifest.apply(entry);
        Ok(())
    }

    /// Completes the live-assembled output (appending any recorded segments
    /// it does not contain yet) and verifies it.
    async fn finish_live(&mut self, settings: &Settings) -> Result<AssemblyReport> {
        let live = self.manifest.live_output.clone().ok_or_else(|| Error::Assembly("no live output".into()))?;
        let path = self.layout.root().join(&live.filename);
        let remaining: Vec<(u32, u64, String)> =
            self.manifest.unappended().map(|s| (s.epoch, s.sequence, s.filename.clone())).collect();
        if !remaining.is_empty() {
            tracing::info!(segments = remaining.len(), "appending remaining segments to the recording");
        }
        let layout = self.layout.clone();
        let fsync = settings.storage.fsync_segments;
        let p = path.clone();
        type Appends = Vec<((u32, u64), std::result::Result<u64, String>)>;
        let results: Appends = tokio::task::spawn_blocking(move || -> Result<Appends> {
            let mut w = LiveWriter::open(&p, live.end, fsync)?;
            let mut out = Vec::with_capacity(remaining.len());
            for (epoch, sequence, file) in remaining {
                let r = w.append(&layout.segment_path(&file)).map_err(|e| e.to_string());
                out.push(((epoch, sequence), r));
            }
            w.close()?;
            Ok(out)
        })
        .await
        .map_err(|e| Error::Assembly(e.to_string()))??;

        let mut report = AssemblyReport::default();
        for ((epoch, sequence), r) in results {
            match r {
                Ok(end) => self.journal_entry(JournalEntry::Appended { epoch, sequence, end }, false).await?,
                Err(why) => report.unusable.push((epoch, sequence, why)),
            }
        }
        let live = self.manifest.live_output.clone().unwrap_or_default();
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let verified = size == live.end && live.end > 0 && assembler::validate_ts_output(&path).is_ok();
        report.outputs.push(OutputRecord { filename: live.filename, size: live.end, segments: live.segments, verified });
        Ok(report)
    }

    async fn snapshot(&self) -> Result<()> {
        let mut m = self.manifest.clone();
        m.sort();
        let path = self.layout.manifest_path();
        tokio::task::spawn_blocking(move || m.save(&path)).await.map_err(|e| Error::Manifest(e.to_string()))?
    }

    async fn finish(
        mut self,
        settings: &Settings,
        end: EndReason,
        assemble: bool,
        leftovers: Vec<Action>,
    ) -> Result<RecordingReport> {
        for a in leftovers {
            match a {
                Action::Missing { epoch, sequence, reason } => {
                    if let Some(m) = &self.metrics {
                        Metrics::add(&m.segments_missing, 1);
                    }
                    self.journal_entry(
                        JournalEntry::Missing(MissingRecord { epoch, sequence, reason, detected_at: Utc::now() }),
                        false,
                    )
                    .await?;
                }
                Action::DiscardFile(p) => {
                    let _ = tokio::fs::remove_file(p).await;
                }
                _ => {}
            }
        }
        self.journal_entry(JournalEntry::Status { status: RecordingStatus::Finalizing, at: Utc::now(), reason: None }, true)
            .await?;
        self.manifest.sort();

        let started = Instant::now();
        let mut assembly: Option<AssemblyReport> = None;
        // Output built while recording: append whatever is left (nothing
        // after a normal stop; the tail after a crash) and verify it.
        if assemble && self.manifest.live_output.is_some() {
            match self.finish_live(settings).await {
                Ok(report) => assembly = Some(report),
                Err(e) => self.warnings.push(format!("live output unusable ({e}); rebuilding from segment files")),
            }
        }
        let mut assemble_full = assemble && assembly.is_none() && !self.manifest.segments.is_empty();
        if assemble_full
            && let Err(e) = crate::util::ensure_free_space(self.layout.root(), self.manifest.total_bytes + ASSEMBLY_MARGIN)
        {
            assemble_full = false;
            self.warnings.push(format!(
                "recording was not assembled ({e}); free some space, then run `kickcapture recover --no-resume` on this directory"
            ));
        }
        if assemble_full {
            let layout = self.layout.clone();
            let manifest = self.manifest.clone();
            let verify = settings.storage.verify_checksums;
            tracing::info!(segments = manifest.segments.len(), "assembling recording");
            match tokio::task::spawn_blocking(move || assembler::assemble(&layout, &manifest, verify))
                .await
                .map_err(|e| Error::Assembly(e.to_string()))?
            {
                Ok(report) => assembly = Some(report),
                Err(e) => self.warnings.push(format!("assembly failed: {e}")),
            }
        }
        if let Some(report) = &assembly {
            for (epoch, sequence, reason) in &report.unusable {
                self.journal_entry(
                    JournalEntry::Discard(MissingRecord {
                        epoch: *epoch,
                        sequence: *sequence,
                        reason: format!("unusable on disk: {reason}"),
                        detected_at: Utc::now(),
                    }),
                    false,
                )
                .await?;
            }
            if let Some(m) = &self.metrics {
                m.assembly_ms.store(started.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
            }
            self.journal_entry(JournalEntry::Outputs { outputs: report.outputs.clone() }, true).await?;
            self.warnings.extend(report.warnings.iter().cloned());
        }
        if self.manifest.live_output.is_none() {
            // A live writer that never received data leaves an empty file.
            let empty = self.layout.root().join(RecordingLayout::output_name(MediaType::Mpegts, 1));
            if std::fs::metadata(&empty).is_ok_and(|m| m.len() == 0) {
                let _ = std::fs::remove_file(empty);
            }
        }

        let assembled_ok = !assemble || assembly.as_ref().is_some_and(AssemblyReport::verified);
        let status = if self.manifest.segments.is_empty() {
            if end.is_clean() { RecordingStatus::Interrupted } else { RecordingStatus::Failed }
        } else if end.is_clean() && self.manifest.missing_segments.is_empty() && assembled_ok {
            RecordingStatus::Completed
        } else {
            RecordingStatus::Interrupted
        };
        self.journal_entry(JournalEntry::Status { status, at: Utc::now(), reason: Some(end.to_string()) }, true)
            .await?;
        self.manifest.sort();
        let metadata = self.manifest.metadata();
        let manifest = self.manifest.clone();
        let layout = self.layout.clone();
        let cleanup = !settings.storage.preserve_segments && assembly.as_ref().is_some_and(AssemblyReport::verified);
        tokio::task::spawn_blocking(move || -> Result<()> {
            manifest.save(&layout.manifest_path())?;
            let json = serde_json::to_vec_pretty(&metadata).map_err(|e| Error::Manifest(e.to_string()))?;
            write_atomic(&layout.metadata_path(), &json)?;
            if cleanup {
                std::fs::remove_dir_all(layout.segments_dir())
                    .map_err(|e| Error::io("removing segment files after verified assembly", e))?;
            }
            Ok(())
        })
        .await
        .map_err(|e| Error::Manifest(e.to_string()))??;

        let m = &self.manifest;
        // Only single-broadcast recordings can be continued seamlessly.
        let continuation = m
            .last_media_sequence
            .filter(|_| m.current_epoch == 0 && end.is_clean())
            .map(|sequence| Continuation { stream_id: m.stream_id.clone(), sequence });
        Ok(RecordingReport {
            dir: self.layout.root().to_path_buf(),
            status,
            end_reason: end,
            segments: m.segments.len() as u64,
            missing: m.missing_segments.len() as u64,
            bytes: m.total_bytes,
            duration_secs: m.total_duration_seconds,
            gaps: m.gap_ranges(),
            outputs: m.outputs.clone(),
            continuation,
            warnings: self.warnings,
        })
    }
}

#[allow(dead_code)]
fn assert_send() {
    fn is_send<T: Send>(_: T) {}
    let _ = |r: &'static Recorder, o: RecordOptions| is_send(r.record(o, CancellationToken::new()));
}
