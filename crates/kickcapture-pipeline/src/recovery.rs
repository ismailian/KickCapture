//! Recovering an interrupted recording: repair it from its journal, resume
//! the stream if it is still live, otherwise finalize what was captured.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result, bail};
use kickcapture_core::{
    Error,
    config::Settings,
    http::HttpClient,
    monitor::Metrics,
    recorder::{EndReason, RecordOptions, Recorder, RecordingReport, RecordingStatus},
    recovery::{RecoveredSession, RecoveryReport, load_session},
    resolver::{StreamResolver, resolver_for_input},
};
use tokio_util::sync::CancellationToken;

use crate::{Reporter, watch::LiveRecording};

#[derive(Debug, Clone, Default)]
pub struct RecoverOptions {
    /// Only repair and assemble; do not reconnect to the stream.
    pub no_resume: bool,
    /// Playlist URL, for recordings made from a direct URL (never stored).
    pub url: Option<String>,
    /// Quality to resume with (default: the recording's own).
    pub quality: Option<String>,
}

/// Loads (and repairs) the session in `dir`.
pub async fn repair(dir: &Path, verify: bool) -> Result<RecoveredSession> {
    let d = dir.to_path_buf();
    Ok(tokio::task::spawn_blocking(move || load_session(&d, verify)).await.context("recovery task")??)
}

/// A readable summary of what the repair did.
pub fn describe(r: &RecoveryReport) -> Vec<String> {
    let mut lines = vec![
        format!("valid segments: {}", r.segments_valid),
        format!("adopted segments: {}", r.segments_adopted),
        format!("invalid segments: {}", r.segments_invalid.len()),
        format!("temp files removed: {}", r.temp_files_removed),
    ];
    for (e, s, why) in r.segments_invalid.iter().take(10) {
        lines.push(format!("  {e}/{s}: {why}"));
    }
    if r.journal_lines_skipped > 0 {
        lines.push(format!("damaged journal lines skipped: {}", r.journal_lines_skipped));
    }
    lines
}

/// Repairs, then resumes (when possible) or finalizes the recording in
/// `dir`. `on_live` is called with the live recording when it resumes.
pub async fn recover(
    settings: &Settings,
    dir: &Path,
    opts: &RecoverOptions,
    reporter: &dyn Reporter,
    on_live: &(dyn Fn(LiveRecording) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<RecordingReport> {
    let session = repair(dir, settings.storage.verify_checksums).await?;
    reporter.info(&format!("Recovery of {}", session.layout.root().display()));
    for l in describe(&session.report) {
        reporter.info(&format!("  {l}"));
    }
    let was_complete = session.manifest.status == RecordingStatus::Completed;
    let offline_reason = if was_complete {
        EndReason::StreamEnded
    } else if opts.no_resume {
        EndReason::Fatal("recording was interrupted; finalized without resuming".into())
    } else {
        EndReason::Fatal("recording was interrupted and the stream is no longer available".into())
    };
    let resume_input = opts.url.clone().or_else(|| session.manifest.source.as_ref().and_then(|s| s.input.clone()));
    let can_resume = !opts.no_resume && !was_complete && settings.storage.resume_interrupted_recordings;
    if can_resume && resume_input.is_none() {
        reporter.warn("This recording was made from a direct playlist URL, which is never stored; give the URL to resume it.");
    }
    if let (true, Some(input)) = (can_resume, resume_input) {
        let http = HttpClient::new(&settings.network)?;
        let resolver: Arc<dyn StreamResolver> = resolver_for_input(&input, http.clone())?;
        if resolver.channel() != session.manifest.channel && opts.url.is_none() {
            bail!("recording channel mismatch");
        }
        let quality = opts
            .quality
            .clone()
            .or_else(|| session.manifest.quality.as_ref().map(|q| q.name.clone()))
            .unwrap_or_else(|| settings.recording.default_quality.clone());
        let output_dir = session.layout.root().to_path_buf();
        let recorder = Recorder::new(settings.clone(), http, resolver, Arc::new(Metrics::new()));
        on_live(LiveRecording::of(&recorder));
        let ropts =
            RecordOptions { quality, output_dir, max_duration: None, max_size: None, assemble: true, continue_after: None };
        match recorder.resume(session.clone(), ropts, cancel.clone()).await {
            Ok(report) => return Ok(report),
            Err(Error::ChannelOffline(_) | Error::ChannelNotFound(_)) => {
                reporter.info("The stream is no longer live; finalizing the captured footage.");
            }
            Err(Error::Cancelled) => {}
            Err(e) => reporter.warn(&format!("Could not resume ({e}); finalizing the captured footage.")),
        }
    }
    Ok(Recorder::finalize_offline(settings, session, offline_reason).await?)
}
