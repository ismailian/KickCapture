//! The library: recordings in the output folder and how far each one has
//! gone through the pipeline (transcript, AI analysis, clips, review,
//! renders, uploads). Scanned off the UI thread.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use chrono::{DateTime, Utc};
use kickcapture_clips::{
    ClipInfo,
    ai::HIGHLIGHTS_FILE,
    clips::list_clips,
    review::{Decision, Review},
    stream::STREAM_TRANSCRIPT_FILE,
    transcript::TRANSCRIPT_FILE,
};
use kickcapture_core::{
    recorder::RecordingStatus,
    storage::{MANIFEST_FILE, Manifest},
};
use kickcapture_pipeline::render::{SHORT_FILE, WIDE_FILE, up_to_date};

use super::{Engine, lock};

/// A clip as the studio shows it.
#[derive(Debug, Clone)]
pub struct ClipEntry {
    pub dir: PathBuf,
    pub info: ClipInfo,
    pub review: Review,
    pub transcript: Option<String>,
    pub short: bool,
    pub wide: bool,
    pub published: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct LibraryEntry {
    pub dir: PathBuf,
    pub channel: String,
    pub title: Option<String>,
    pub category: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub status: RecordingStatus,
    pub end_reason: Option<String>,
    pub duration: f64,
    pub bytes: u64,
    pub segments: usize,
    pub missing: usize,
    pub has_output: bool,
    pub has_chat: bool,
    pub has_transcript: bool,
    pub has_highlights: bool,
    pub clips: Vec<ClipEntry>,
}

impl LibraryEntry {
    pub fn kept(&self) -> usize {
        self.clips.iter().filter(|c| c.review.decision == Decision::Keep).count()
    }
    pub fn rendered(&self) -> usize {
        self.clips.iter().filter(|c| c.short || c.wide).count()
    }
    pub fn published(&self) -> usize {
        self.clips.iter().filter(|c| !c.published.is_empty()).count()
    }
    /// Can be clipped (finished MPEG-TS recording with its output).
    pub fn clippable(&self) -> bool {
        self.status.is_terminal() && self.has_output
    }
    pub fn needs_recovery(&self) -> bool {
        !self.status.is_terminal() || !self.has_output
    }
}

#[derive(Debug, Default)]
pub struct LibraryState {
    pub entries: Vec<LibraryEntry>,
    pub scanning: bool,
    pub scanned_at: Option<Instant>,
    pub error: Option<String>,
}

impl Engine {
    /// Rescans the output folder in the background.
    pub fn rescan_library(self: &Arc<Self>) {
        {
            let mut l = lock(&self.library);
            if l.scanning {
                return;
            }
            l.scanning = true;
        }
        let root = self.output_dir();
        let e = Arc::clone(self);
        self.rt.spawn_blocking(move || {
            let r = scan(&root);
            let mut l = lock(&e.library);
            l.scanning = false;
            l.scanned_at = Some(Instant::now());
            match r {
                Ok(entries) => {
                    l.entries = entries;
                    l.error = None;
                }
                Err(err) => l.error = Some(err),
            }
            drop(l);
            e.repaint();
        });
    }

    /// Re-reads one recording (after a job changed it).
    pub fn refresh_entry(self: &Arc<Self>, dir: &Path) {
        let e = Arc::clone(self);
        let dir = dir.to_path_buf();
        self.rt.spawn_blocking(move || {
            let fresh = entry(&dir);
            let mut l = lock(&e.library);
            match (fresh, l.entries.iter().position(|x| x.dir == dir)) {
                (Some(f), Some(i)) => l.entries[i] = f,
                (Some(f), None) => {
                    l.entries.push(f);
                    l.entries.sort_by_key(|e| std::cmp::Reverse(e.started_at));
                }
                (None, Some(i)) => {
                    l.entries.remove(i);
                }
                (None, None) => {}
            }
            drop(l);
            e.repaint();
        });
    }
}

/// `<root>/<channel>/<timestamp>/manifest.json`, newest first.
fn scan(root: &Path) -> Result<Vec<LibraryEntry>, String> {
    let mut out = Vec::new();
    let channels = match std::fs::read_dir(root) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(format!("cannot read {}: {e}", root.display())),
    };
    for ch in channels.flatten().filter(|e| e.path().is_dir()) {
        let Ok(recs) = std::fs::read_dir(ch.path()) else { continue };
        for r in recs.flatten() {
            if let Some(e) = entry(&r.path()) {
                out.push(e);
            }
        }
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.started_at));
    Ok(out)
}

fn entry(dir: &Path) -> Option<LibraryEntry> {
    let m = Manifest::load(&dir.join(MANIFEST_FILE)).ok()?;
    let clips = list_clips(dir)
        .unwrap_or_default()
        .into_iter()
        .map(|(cdir, info)| clip_entry(cdir, info))
        .collect();
    Some(LibraryEntry {
        channel: m.channel.clone(),
        title: m.title.clone(),
        category: m.category.clone(),
        started_at: m.started_at,
        status: m.status,
        end_reason: m.end_reason.clone(),
        duration: m.total_duration_seconds,
        bytes: m.total_bytes,
        segments: m.segments.len(),
        missing: m.missing_segments.len(),
        has_output: m.outputs.iter().any(|o| o.size > 0),
        has_chat: dir.join(kickcapture_core::kick::chat::CHAT_FILE).is_file(),
        has_transcript: dir.join(STREAM_TRANSCRIPT_FILE).is_file(),
        has_highlights: dir.join(HIGHLIGHTS_FILE).is_file(),
        clips,
        dir: dir.to_path_buf(),
    })
}

pub fn clip_entry(dir: PathBuf, info: ClipInfo) -> ClipEntry {
    let transcript = std::fs::read(dir.join(TRANSCRIPT_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<kickcapture_clips::transcript::ClipTranscript>(&b).ok())
        .map(|t| t.text);
    ClipEntry {
        review: Review::load(&dir).unwrap_or_default(),
        short: up_to_date(&dir, &dir.join(SHORT_FILE)),
        wide: up_to_date(&dir, &dir.join(WIDE_FILE)),
        published: kickcapture_youtube::publish::published_videos(&dir)
            .unwrap_or_default()
            .into_iter()
            .map(|(f, id)| (f, kickcapture_youtube::video_url(&id)))
            .collect(),
        transcript,
        info,
        dir,
    }
}
