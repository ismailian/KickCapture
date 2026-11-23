//! Making clips: detection options, optional AI moments, cutting.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kickcapture_clips::{
    CLIPS_DIR, ClipOptions, MakeReport, detect::DetectOptions, make_clips, transcript::SnapOptions,
};
use kickcapture_core::{
    config::Settings,
    storage::{MANIFEST_FILE, Manifest},
};
use tokio_util::sync::CancellationToken;

use crate::{
    Reporter,
    highlights::{MomentOptions, find_moments},
    openai_client,
};

/// What to make clips with.
#[derive(Debug, Clone)]
pub struct ClipJob {
    pub dir: PathBuf,
    /// Let the language model pick moments (transcribing first if needed).
    pub ai: bool,
    pub moments: MomentOptions,
    /// Replace existing clips.
    pub force: bool,
    /// At most this many clips (default: per hour of stream).
    pub max: Option<usize>,
    pub min_score: Option<f32>,
    /// Seconds.
    pub min_gap: f64,
    pub before: f64,
    pub after: f64,
    pub chat_lag: f64,
}

impl ClipJob {
    pub fn new(dir: &Path) -> Self {
        let d = DetectOptions::default();
        Self {
            dir: dir.to_path_buf(),
            ai: false,
            moments: MomentOptions::default(),
            force: false,
            max: None,
            min_score: None,
            min_gap: d.min_gap,
            before: d.pre,
            after: d.post,
            chat_lag: d.chat_lag,
        }
    }

    /// Detection options (the clip count follows the stream length).
    pub fn detect_options(&self, settings: &Settings) -> DetectOptions {
        let hours = Manifest::load(&self.dir.join(MANIFEST_FILE)).map(|m| m.total_duration_seconds / 3600.0).unwrap_or(0.0);
        let max_clips = match self.max {
            Some(n) => n.max(1),
            None => {
                let per_hour = if self.ai { settings.highlights.clips_per_hour } else { 6.0 };
                ((hours * per_hour).ceil() as usize).max(3)
            }
        };
        DetectOptions {
            chat_lag: self.chat_lag,
            min_score: self.min_score.unwrap_or(DetectOptions::default().min_score).clamp(0.0, 6.0),
            max_clips,
            min_gap: self.min_gap,
            pre: self.before,
            post: self.after,
            ..DetectOptions::default()
        }
    }
}

/// Finds the moments (with the model when `job.ai`) and cuts the clips.
pub async fn clip_recording(
    settings: &Settings,
    job: &ClipJob,
    reporter: &dyn Reporter,
    cancel: &CancellationToken,
) -> Result<MakeReport> {
    if job.dir.join(CLIPS_DIR).exists() && !job.force {
        bail!("{} already has clips (you may have reviewed them); replace them explicitly", job.dir.display());
    }
    let detect = job.detect_options(settings);
    let t = &settings.transcription;
    let snap = t.snap_to_sentences.then_some(SnapOptions { max_shift: t.context_seconds as f64, max_len: detect.max_len });
    let ai = if job.ai {
        let client = openai_client(settings)?;
        let r = find_moments(settings, &client, &job.dir, &job.moments, &detect, reporter, cancel).await?;
        Some(r.moments)
    } else {
        None
    };
    reporter.info(&format!("Analysing audio and chat of {} ...", job.dir.display()));
    let opts = ClipOptions { detect, force: job.force, snap, ai };
    let d = job.dir.clone();
    Ok(tokio::task::spawn_blocking(move || make_clips(&d, &opts)).await.context("clip task")??)
}
