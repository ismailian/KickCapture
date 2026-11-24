//! Long-running work, one job per action: inspect, verify, recover, the
//! clip pipeline, render, publish. Each job shows its steps, a progress
//! bar and its log lines, and can be cancelled.

use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Instant,
};

use kickcapture_clips::review::{Decision, Review};
use kickcapture_core::{
    inspect::{InspectReport, inspect},
    recovery::verify,
    util::{format_bytes, format_hms, secs_f64},
};
use kickcapture_pipeline::{
    Reporter,
    clipping::{ClipJob, clip_recording},
    highlights::MomentOptions,
    is_cancelled,
    recovery::{RecoverOptions, recover},
    render::{RenderRequest, Rendered, describe, render_clip, select_clips},
    watch::LiveRecording,
};
use kickcapture_render::Ffmpeg;
use tokio_util::sync::CancellationToken;

use super::{Engine, FeedKind, lock, slots::SlotSource};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Inspect,
    Verify,
    Recover,
    Clip,
    Render,
    Publish,
    SignIn,
}

impl JobKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Inspect => "Inspect",
            Self::Verify => "Verify",
            Self::Recover => "Recover",
            Self::Clip => "Clip",
            Self::Render => "Render",
            Self::Publish => "Publish",
            Self::SignIn => "YouTube sign-in",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Running,
    Done,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct JobProgress {
    pub stage: String,
    pub done: u64,
    pub total: u64,
    pub unit: String,
}

#[derive(Debug)]
pub struct Job {
    pub id: u64,
    pub kind: JobKind,
    pub title: String,
    pub target: PathBuf,
    pub state: JobState,
    pub steps: Vec<&'static str>,
    pub step: usize,
    pub progress: Option<JobProgress>,
    pub lines: Vec<String>,
    pub cancel: CancellationToken,
    pub started: Instant,
    pub ended: Option<Instant>,
}

impl Job {
    pub fn is_running(&self) -> bool {
        self.state == JobState::Running
    }
}

/// The steps of the one-click clip pipeline.
pub const CLIP_STEPS: &[&str] = &["Transcribe", "Find moments", "Cut clips", "Render Shorts"];

/// A job's [`Reporter`]: lines, progress and steps go to its entry.
pub struct JobReporter {
    engine: Weak<Engine>,
    id: u64,
}

impl JobReporter {
    fn with(&self, f: impl FnOnce(&mut Job)) {
        if let Some(e) = self.engine.upgrade() {
            if let Some(j) = lock(&e.jobs).iter_mut().find(|j| j.id == self.id) {
                f(j);
            }
            e.repaint();
        }
    }

    pub fn step(&self, i: usize) {
        let mut log = None;
        self.with(|j| {
            if j.step != i
                && let Some(s) = j.steps.get(i)
            {
                log = Some(format!("{} {}: {s}", j.kind.label(), j.title));
            }
            j.step = i;
            j.progress = None;
        });
        if let Some(l) = log {
            tracing::info!(target: "job", "{l}");
        }
    }

    /// Adds a line to the job and writes it to the log (LOGS tab, target
    /// `job`), prefixed with the job's kind and title.
    fn push(&self, msg: String, level: tracing::Level) {
        let mut tag = None;
        self.with(|j| {
            tag = Some(format!("{} {}", j.kind.label(), j.title));
            // The clip pipeline's own messages mark its steps.
            if j.kind == JobKind::Clip && msg.starts_with("Analysing audio") {
                j.step = j.step.max(2);
            }
            if j.lines.len() == 400 {
                j.lines.remove(0);
            }
            j.lines.push(msg.clone());
        });
        let Some(tag) = tag else { return };
        match level {
            tracing::Level::ERROR => tracing::error!(target: "job", "{tag}: {msg}"),
            tracing::Level::WARN => tracing::warn!(target: "job", "{tag}: {msg}"),
            _ => tracing::info!(target: "job", "{tag}: {msg}"),
        }
    }
}

impl Reporter for JobReporter {
    fn info(&self, msg: &str) {
        self.push(msg.trim().to_owned(), tracing::Level::INFO);
    }

    fn warn(&self, msg: &str) {
        self.push(format!("! {}", msg.trim()), tracing::Level::WARN);
    }

    fn progress(&self, stage: &str, done: u64, total: u64, unit: &str) {
        self.with(|j| {
            if j.kind == JobKind::Clip {
                if stage == "Transcribing" {
                    j.step = 0;
                } else if stage == "Finding moments" {
                    j.step = 1;
                }
            }
            j.progress = Some(JobProgress { stage: stage.to_owned(), done, total, unit: unit.to_owned() });
        });
    }

    fn step_done(&self) {
        self.with(|j| j.progress = None);
    }
}

/// Clip pipeline choices (the one-click button uses the defaults).
#[derive(Debug, Clone)]
pub struct ClipPipelineOptions {
    pub ai: bool,
    /// Replace clips made before.
    pub replace: bool,
    /// Render 9:16 Shorts at the end.
    pub render: bool,
    pub moments: MomentOptions,
    pub max: Option<usize>,
}

impl Default for ClipPipelineOptions {
    fn default() -> Self {
        Self { ai: true, replace: false, render: true, moments: MomentOptions::default(), max: None }
    }
}

impl Engine {
    /// Whether a job is running on `target`.
    pub fn job_running_on(&self, target: &Path) -> bool {
        lock(&self.jobs).iter().any(|j| j.is_running() && j.target == target)
    }

    pub fn cancel_job(&self, id: u64) {
        if let Some(j) = lock(&self.jobs).iter().find(|j| j.id == id) {
            j.cancel.cancel();
        }
    }

    pub fn clear_finished_jobs(&self) {
        lock(&self.jobs).retain(Job::is_running);
    }

    /// Starts `work` as a job; it ends Done, Failed or Cancelled.
    pub fn spawn_job<F, Fut>(self: &Arc<Self>, kind: JobKind, title: String, target: &Path, steps: Vec<&'static str>, work: F) -> u64
    where
        F: FnOnce(Arc<Engine>, Arc<JobReporter>, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<String>> + Send + 'static,
    {
        let id = self.next_id();
        let cancel = self.shutdown.child_token();
        lock(&self.jobs).push(Job {
            id,
            kind,
            title: title.clone(),
            target: target.to_path_buf(),
            state: JobState::Running,
            steps,
            step: 0,
            progress: None,
            lines: Vec::new(),
            cancel: cancel.clone(),
            started: Instant::now(),
            ended: None,
        });
        self.repaint();
        tracing::info!(target: "job", "{} {title}: started", kind.label());
        let e = Arc::clone(self);
        let reporter = Arc::new(JobReporter { engine: Arc::downgrade(self), id });
        let target = target.to_path_buf();
        self.rt.spawn(async move {
            let result = work(Arc::clone(&e), Arc::clone(&reporter), cancel.clone()).await;
            let (state, feed) = match result {
                Ok(summary) => {
                    if !summary.is_empty() {
                        reporter.info(&summary);
                    }
                    (JobState::Done, (FeedKind::Job, format!("{}: done{}", kind.label(), if summary.is_empty() { String::new() } else { format!(" ({summary})") })))
                }
                Err(err) if is_cancelled(&err) || cancel.is_cancelled() => (JobState::Cancelled, (FeedKind::Job, format!("{}: cancelled", kind.label()))),
                Err(err) => {
                    let msg = format!("{err:#}");
                    reporter.push(format!("! {msg}"), tracing::Level::ERROR);
                    (JobState::Failed(msg.clone()), (FeedKind::Failed, format!("{} failed: {msg}", kind.label())))
                }
            };
            let state_log = match &state {
                JobState::Done => Some("done"),
                JobState::Cancelled => Some("cancelled"),
                _ => None,
            };
            if let Some(j) = lock(&e.jobs).iter_mut().find(|j| j.id == id) {
                j.state = state;
                j.ended = Some(Instant::now());
                j.progress = None;
            }
            if let Some(s) = state_log {
                tracing::info!(target: "job", "{} {title}: {s}", kind.label());
            }
            e.feed(feed.0, &title, feed.1);
            if !target.as_os_str().is_empty() {
                e.refresh_entry(library_dir(&target));
            }
        });
        id
    }

    /// FFmpeg: bundled next to the app, else configured, else from the PATH.
    pub async fn ffmpeg(&self) -> anyhow::Result<Ffmpeg> {
        let configured = self.settings().render.ffmpeg.clone();
        let path = configured.or_else(crate::assets::bundled_ffmpeg);
        Ok(Ffmpeg::locate(path.as_deref()).await?)
    }

    pub fn inspect_job(self: &Arc<Self>, dir: &Path) {
        let d = dir.to_path_buf();
        self.spawn_job(JobKind::Inspect, short_name(dir), dir, vec!["Inspect"], move |_, r, _| async move {
            let p = d.clone();
            let report = tokio::task::spawn_blocking(move || inspect(&p)).await??;
            for line in describe_inspect(&report) {
                r.info(&line);
            }
            Ok(String::new())
        });
    }

    pub fn verify_job(self: &Arc<Self>, dir: &Path) {
        let d = dir.to_path_buf();
        self.spawn_job(JobKind::Verify, short_name(dir), dir, vec!["Verify checksums"], move |_, r, _| async move {
            let p = d.clone();
            let v = tokio::task::spawn_blocking(move || verify(&p)).await??;
            r.info(&format!("Segments checked: {}", v.segments_checked));
            for (e, s, why) in v.bad_segments.iter().take(50) {
                r.info(&format!("! segment {e}/{s}: {why}"));
            }
            let ok = v.bad_segments.is_empty() && v.bad_inits.is_empty();
            if !ok {
                anyhow::bail!("{} damaged segment(s); recover the recording to rebuild it", v.bad_segments.len() + v.bad_inits.len());
            }
            Ok("all segments intact".into())
        });
    }

    pub fn recover_job(self: &Arc<Self>, dir: &Path, no_resume: bool) {
        let d = dir.to_path_buf();
        let steps = if no_resume { vec!["Repair", "Finalize"] } else { vec!["Repair", "Resume or finalize"] };
        self.spawn_job(JobKind::Recover, short_name(dir), dir, steps, move |e, r, cancel| async move {
            let settings = e.settings();
            let opts = RecoverOptions { no_resume, ..RecoverOptions::default() };
            let channel = short_name(&d);
            let engine = Arc::clone(&e);
            let slot = std::sync::Mutex::new(None);
            let on_live = |live: LiveRecording| {
                r.step(1);
                // A resumed recording shows up in the grid when a slot is free.
                if let Some((id, _)) = engine.add_recover_slot(&channel, live) {
                    *lock(&slot) = Some(id);
                }
            };
            let result = recover(&settings, &d, &opts, r.as_ref(), &on_live, &cancel).await;
            if let Some(id) = *lock(&slot) {
                engine.finish_recover_slot(id, result.as_ref().ok());
            }
            let report = result?;
            e.rescan_library();
            Ok(format!("{} · {} · {} missing", report.status.label(), format_hms(secs_f64(report.duration_secs)), report.missing))
        });
    }

    /// The one-click pipeline: transcript -> moments -> clips -> Shorts.
    pub fn clip_job(self: &Arc<Self>, dir: &Path, opts: ClipPipelineOptions) {
        let d = dir.to_path_buf();
        let steps = if opts.render { CLIP_STEPS.to_vec() } else { CLIP_STEPS[..3].to_vec() };
        self.spawn_job(JobKind::Clip, short_name(dir), dir, steps, move |e, r, cancel| async move {
            let settings = e.settings();
            let mut job = ClipJob::new(&d);
            job.ai = opts.ai;
            job.force = opts.replace;
            job.moments = opts.moments.clone();
            job.max = opts.max;
            if !opts.ai {
                r.step(2);
            }
            let report = clip_recording(&settings, &job, r.as_ref(), &cancel).await?;
            r.info(&format!("{} clip(s) cut; {} with subtitles", report.clips.len(), report.transcribed));
            if !opts.render || report.clips.is_empty() {
                return Ok(format!("{} clips", report.clips.len()));
            }
            r.step(3);
            let ffmpeg = e.ffmpeg().await?;
            let mut req = RenderRequest::from_settings(&settings.render)?;
            req.formats = vec![true];
            let (mut made, total) = (0, report.clips.len());
            for (i, (clip, _)) in report.clips.iter().enumerate() {
                r.info(&format!("Rendering clip {} of {total} ...", i + 1));
                if render_clip(&settings.render, &ffmpeg, clip, &req, r.as_ref(), &cancel).await.is_ok() {
                    made += 1;
                }
            }
            Ok(format!("{total} clips, {made} Shorts rendered"))
        });
    }

    /// Renders clips of a recording (kept ones with `approved_only`).
    pub fn render_job(self: &Arc<Self>, target: &Path, approved_only: bool, req: RenderRequest) {
        let t = target.to_path_buf();
        self.spawn_job(JobKind::Render, short_name(target), library_dir(target), vec!["Render"], move |e, r, cancel| async move {
            let settings = e.settings();
            let clips = select_clips(std::slice::from_ref(&t), approved_only)?;
            let ffmpeg = e.ffmpeg().await?;
            let (mut made, mut fresh) = (0, 0);
            for clip in &clips {
                for out in render_clip(&settings.render, &ffmpeg, clip, &req, r.as_ref(), &cancel).await? {
                    match out {
                        Rendered::Made { file, layout, .. } => {
                            made += 1;
                            r.info(&format!("{}: {file} ({})", short_name(clip), describe(&layout)));
                        }
                        Rendered::UpToDate { .. } => fresh += 1,
                    }
                }
            }
            Ok(format!("{made} rendered, {fresh} up to date"))
        });
    }

    /// Saves your decision about a clip.
    pub fn set_review(self: &Arc<Self>, clip: &Path, decision: Decision, title: Option<String>, description: Option<String>) {
        let mut r = Review { decision, title, description, updated_at: None };
        if let Err(err) = r.save(clip) {
            self.feed(FeedKind::Failed, "", format!("could not save the review: {err}"));
        }
        self.refresh_entry(library_dir(clip));
    }

    fn add_recover_slot(&self, channel: &str, live: LiveRecording) -> Option<(u64, ())> {
        let mut slots = lock(&self.slots);
        if slots.iter().filter(|s| s.state.is_active()).count() >= super::MAX_SLOTS {
            return None;
        }
        if slots.len() >= super::MAX_SLOTS
            && let Some(i) = slots.iter().position(|s| !s.state.is_active())
        {
            slots.remove(i);
        }
        let id = self.next_id();
        slots.push(super::Slot {
            id,
            channel: channel.to_owned(),
            source: SlotSource::Recover,
            state: super::SlotState::Recording,
            live: Some(live),
            cancel: self.shutdown.child_token(),
            started: Instant::now(),
            summary: "resumed".into(),
            preview: None,
            preview_off: false,
        });
        Some((id, ()))
    }

    fn finish_recover_slot(&self, id: u64, report: Option<&kickcapture_core::recorder::RecordingReport>) {
        if let Some(s) = lock(&self.slots).iter_mut().find(|s| s.id == id) {
            s.state = match report {
                Some(r) => super::SlotState::Finished(Box::new(r.clone())),
                None => super::SlotState::Failed("recovery stopped".into()),
            };
            s.preview = None;
        }
        self.repaint();
    }
}

/// `<channel>/<timestamp>` (or `.../clips/NN`) for titles.
pub fn short_name(p: &Path) -> String {
    let parts: Vec<String> = p.components().rev().take(3).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let parts: Vec<&String> = parts.iter().rev().collect();
    if parts.len() == 3 && parts[1] == "clips" {
        format!("clip {}", parts[2])
    } else {
        parts.iter().rev().take(2).rev().map(|s| s.as_str()).collect::<Vec<_>>().join("/")
    }
}

/// The recording directory of a clip or recording path.
pub fn library_dir(p: &Path) -> &Path {
    match p.parent() {
        Some(parent) if parent.file_name().is_some_and(|n| n == "clips") => parent.parent().unwrap_or(p),
        _ => p,
    }
}

pub fn describe_inspect(report: &InspectReport) -> Vec<String> {
    match report {
        InspectReport::Ts(r) => vec![
            "Container: MPEG-TS".into(),
            format!("Size: {}", format_bytes(r.size)),
            format!("Packets: {}", r.packets),
            format!("Duration (PCR): {}", r.duration_secs.map(|d| format_hms(secs_f64(d))).unwrap_or_else(|| "-".into())),
            format!("Sync losses: {} · PCR discontinuities: {} · continuity errors: {}", r.sync_losses, r.pcr_discontinuities, r.continuity_errors),
        ],
        InspectReport::Mp4(r) => vec![
            "Container: ISO-BMFF / MP4".into(),
            format!("Size: {}", format_bytes(r.size)),
            format!("Structure: {}", r.error.clone().map(|e| format!("DAMAGED ({e})")).unwrap_or_else(|| "valid".into())),
        ],
        InspectReport::Recording { manifest: m, journal_lines_skipped } => {
            let mut v = vec![
                format!("Channel: {}", m.channel),
                format!("Title: {}", m.title.clone().unwrap_or_default()),
                format!("Status: {}{}", m.status, m.end_reason.as_ref().map(|r| format!(" ({r})")).unwrap_or_default()),
                format!("Quality: {}", m.quality.as_ref().map(|q| q.name.clone()).unwrap_or_default()),
                format!("Duration: {} · size {}", format_hms(secs_f64(m.total_duration_seconds)), format_bytes(m.total_bytes)),
                format!("Segments: {} · missing {} · sessions {}", m.segments.len(), m.missing_segments.len(), m.sessions),
            ];
            for (e, a, b) in m.gap_ranges().iter().take(10) {
                v.push(format!("gap: epoch {e}, sequences {a}-{b}"));
            }
            for o in &m.outputs {
                v.push(format!("Output: {} ({}, verified: {})", o.filename, format_bytes(o.size), o.verified));
            }
            if *journal_lines_skipped > 0 {
                v.push(format!("Journal: {journal_lines_skipped} damaged line(s) skipped"));
            }
            v
        }
    }
}
