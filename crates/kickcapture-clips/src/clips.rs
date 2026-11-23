//! Detected moments -> `clips/NN/clip.ts` + `clip.json`.

use std::{
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    Error, HOP_SECONDS, Result, audio,
    chat::{ChatSignal, chat_signal, is_hype_token, is_meaningful, tokens},
    ai::{AiMoment, combine},
    detect::{DetectOptions, Moment, Scores, detect, score},
    stream::StreamTranscript,
    timeline::Timeline,
    transcript::{SnapOptions, TranscriptionJob},
};

pub const CLIPS_DIR: &str = "clips";
pub const CLIP_FILE: &str = "clip.ts";
pub const CLIP_INFO: &str = "clip.json";
pub const INDEX_FILE: &str = "index.json";
pub const CLIP_INFO_VERSION: u32 = 1;

#[derive(Debug, Clone, Default)]
pub struct ClipOptions {
    pub detect: DetectOptions,
    /// Replace an existing `clips/` directory.
    pub force: bool,
    /// With a whole-stream transcript (with timestamps): move cuts to
    /// sentence boundaries like this. Clips get their transcript either way.
    pub snap: Option<SnapOptions>,
    /// Moments a language model picked (see [`crate::ai`]); combined with
    /// the audio and chat signals.
    pub ai: Option<Vec<AiMoment>>,
}

/// `clip.json`: what was cut and why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipInfo {
    pub version: u32,
    /// 1-based, in time order.
    pub index: usize,
    pub file: String,
    pub channel: String,
    pub title: Option<String>,
    pub category: Option<String>,
    pub recording_id: String,
    pub recording_started_at: Option<DateTime<Utc>>,
    /// Stream time (seconds into `recording.ts`) of the clip and its peak.
    pub start: f64,
    pub end: f64,
    pub duration: f64,
    pub peak: f64,
    /// Wall-clock time of the clip's first frame.
    pub wall_start: Option<DateTime<Utc>>,
    pub score: f32,
    pub audio_score: f32,
    pub chat_score: f32,
    pub loudness_above_baseline_db: f32,
    pub chat_ratio: f32,
    pub chat_messages: u32,
    /// Most common words / emotes in chat right after the moment.
    pub chat_top: Vec<String>,
    /// A few chat messages from right after the moment (text only).
    pub chat_sample: Vec<String>,
    /// Segments copied into the clip.
    pub segments: Vec<(u32, u64)>,
    /// `(start, end)` before the cuts were moved to sentence boundaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<(f64, f64)>,
    /// What the language model said about this moment, when it picked it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai: Option<AiMoment>,
}

impl ClipInfo {
    pub fn load(dir: &Path) -> Result<Self> {
        let p = dir.join(CLIP_INFO);
        let bytes = std::fs::read(&p).map_err(|e| Error::io(format!("reading {}", p.display()), e))?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Recording(format!("{} is damaged: {e}", p.display())))
    }

    /// Short human summary of why this moment was picked.
    pub fn reasons(&self) -> String {
        let mut r = Vec::new();
        if let Some(a) = &self.ai {
            r.push(format!("{} {}/10: {}", a.category, a.score, a.title));
        }
        if self.audio_score >= 1.0 {
            r.push(format!("audio +{:.0} dB", self.loudness_above_baseline_db));
        }
        if self.chat_score >= 1.0 {
            r.push(format!("chat x{:.1} ({} msgs)", self.chat_ratio, self.chat_messages));
        }
        if !self.chat_top.is_empty() {
            r.push(self.chat_top.iter().take(3).cloned().collect::<Vec<_>>().join(" "));
        }
        if r.is_empty() { "-".into() } else { r.join(", ") }
    }
}

#[derive(Debug)]
pub struct MakeReport {
    pub clips: Vec<(PathBuf, ClipInfo)>,
    pub recording_seconds: f64,
    /// Chat messages used (0 = audio only).
    pub chat_messages: usize,
    /// Clips that got their transcript from the stream transcript.
    pub transcribed: usize,
}

/// Detects highlights in the recording in `dir` and cuts them into `dir/clips/`.
pub fn make_clips(dir: &Path, opts: &ClipOptions) -> Result<MakeReport> {
    let clips_dir = dir.join(CLIPS_DIR);
    if clips_dir.exists() && !opts.force {
        return Err(Error::Recording(format!(
            "{} already exists (pass --force to replace it; published clips keep their YouTube videos)",
            clips_dir.display()
        )));
    }
    let Signals { timeline, scores, chat } = signals(dir, &opts.detect)?;
    if timeline.duration < opts.detect.min_len {
        return Err(Error::Recording("the recording is shorter than one clip".into()));
    }
    let moments: Vec<(Moment, Option<AiMoment>)> = match &opts.ai {
        Some(ai) => {
            // More signal candidates: the model's picks displace some.
            let wide = DetectOptions { max_clips: opts.detect.max_clips * 3, ..opts.detect.clone() };
            let signal = detect(&scores, timeline.duration, &wide);
            combine(&scores, signal, ai, timeline.duration, &opts.detect)
        }
        None => detect(&scores, timeline.duration, &opts.detect).into_iter().map(|m| (m, None)).collect(),
    };
    tracing::info!(moments = moments.len(), chat = chat.total_messages, "highlights detected");

    // Build the new set next to the old one, then swap.
    let tmp = dir.join(".clips.tmp");
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp).map_err(|e| Error::io(format!("removing {}", tmp.display()), e))?;
    }
    std::fs::create_dir_all(&tmp).map_err(|e| Error::io(format!("creating {}", tmp.display()), e))?;
    let mut src =
        std::fs::File::open(&timeline.output).map_err(|e| Error::io(format!("opening {}", timeline.output.display()), e))?;
    let mut infos = Vec::with_capacity(moments.len());
    for (i, (m, ai)) in moments.iter().enumerate() {
        let Some(range) = timeline.covering(m.start, m.end) else { continue };
        let spans = &timeline.spans[range];
        let (first, last) = (&spans[0], &spans[spans.len() - 1]);
        let name = format!("{:02}", i + 1);
        let clip_dir = tmp.join(&name);
        std::fs::create_dir_all(&clip_dir).map_err(|e| Error::io(format!("creating {}", clip_dir.display()), e))?;
        let len = last.offset + last.size - first.offset;
        copy_range(&mut src, first.offset, len, &clip_dir.join(CLIP_FILE))?;
        sync_file(&clip_dir.join(CLIP_FILE))?;
        let (chat_top, chat_sample) = chat_context(&chat, m, &opts.detect);
        let mf = &timeline.manifest;
        let info = ClipInfo {
            version: CLIP_INFO_VERSION,
            index: i + 1,
            file: CLIP_FILE.into(),
            channel: mf.channel.clone(),
            title: mf.title.clone(),
            category: mf.category.clone(),
            recording_id: mf.recording_id.clone(),
            recording_started_at: mf.started_at,
            start: first.start,
            end: last.end(),
            duration: last.end() - first.start,
            peak: m.peak,
            wall_start: first.wall,
            score: m.score,
            audio_score: m.audio_score,
            chat_score: m.chat_score,
            loudness_above_baseline_db: m.loudness_above_baseline_db,
            chat_ratio: m.chat_ratio,
            chat_messages: m.chat_messages,
            chat_top,
            chat_sample,
            segments: spans.iter().map(|s| s.key).collect(),
            original: None,
            ai: ai.clone(),
        };
        write_json(&clip_dir.join(CLIP_INFO), &info)?;
        infos.push((name, info));
    }
    let index: Vec<_> = infos
        .iter()
        .map(|(name, i)| {
            serde_json::json!({
                "clip": name, "start": i.start, "end": i.end, "score": i.score, "reasons": i.reasons(),
                "title": i.ai.as_ref().map(|a| a.title.clone()), "category": i.ai.as_ref().map(|a| a.category.clone()),
            })
        })
        .collect();
    write_json(&tmp.join(INDEX_FILE), &index)?;
    if clips_dir.exists() {
        std::fs::remove_dir_all(&clips_dir).map_err(|e| Error::io(format!("removing {}", clips_dir.display()), e))?;
    }
    std::fs::rename(&tmp, &clips_dir).map_err(|e| Error::io(format!("creating {}", clips_dir.display()), e))?;
    let mut clips: Vec<(PathBuf, ClipInfo)> = infos.into_iter().map(|(name, i)| (clips_dir.join(name), i)).collect();
    // A whole-stream transcript gives every clip its transcript and
    // subtitles for free.
    let mut transcribed = 0;
    if let Some(st) = StreamTranscript::load(dir)?.filter(|t| t.timestamps && t.recording_id == timeline.manifest.recording_id) {
        for (path, info) in &mut clips {
            match TranscriptionJob::from_stream(path, &st, opts.snap) {
                Ok(_) => {
                    *info = ClipInfo::load(path)?;
                    transcribed += 1;
                }
                Err(e) => tracing::warn!(clip = %path.display(), error = %e, "no transcript for this clip"),
            }
        }
    }
    Ok(MakeReport { clips, recording_seconds: timeline.duration, chat_messages: chat.total_messages, transcribed })
}

/// The recording's timeline and per-half-second signal scores.
#[derive(Debug)]
pub struct Signals {
    pub timeline: Timeline,
    pub scores: Scores,
    pub chat: ChatSignal,
}

/// Loads the recording in `dir` and scores its audio (cached in
/// `.loudness`) and chat.
pub fn signals(dir: &Path, opts: &DetectOptions) -> Result<Signals> {
    let timeline = Timeline::load(dir)?;
    let loudness = audio::loudness_cached(&timeline, dir)?;
    let chat = chat_signal(dir, &timeline)?;
    let scores = score(&loudness, Some(&chat), opts);
    Ok(Signals { timeline, scores, chat })
}

/// Lists the clips of a recording (sorted by index).
pub fn list_clips(dir: &Path) -> Result<Vec<(PathBuf, ClipInfo)>> {
    let clips_dir = dir.join(CLIPS_DIR);
    let mut out = Vec::new();
    let entries = match std::fs::read_dir(&clips_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(Error::io(format!("reading {}", clips_dir.display()), e)),
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.join(CLIP_INFO).is_file()
            && let Ok(info) = ClipInfo::load(&p)
        {
            out.push((p, info));
        }
    }
    out.sort_by_key(|(_, i)| i.index);
    Ok(out)
}

/// Writes the segments `range` of the recording to `dest`, atomically.
pub(crate) fn write_clip(timeline: &Timeline, range: std::ops::Range<usize>, dest: &Path) -> Result<()> {
    let spans = timeline.spans.get(range).filter(|s| !s.is_empty()).ok_or_else(|| Error::Recording("empty clip".into()))?;
    let (first, last) = (&spans[0], &spans[spans.len() - 1]);
    let mut src =
        std::fs::File::open(&timeline.output).map_err(|e| Error::io(format!("opening {}", timeline.output.display()), e))?;
    let tmp = dest.with_extension("ts.tmp");
    copy_range(&mut src, first.offset, last.offset + last.size - first.offset, &tmp)?;
    sync_file(&tmp)?;
    std::fs::rename(&tmp, dest).map_err(|e| Error::io(format!("replacing {}", dest.display()), e))
}

fn sync_file(p: &Path) -> Result<()> {
    // Windows needs a writable handle to flush a file.
    std::fs::OpenOptions::new()
        .write(true)
        .open(p)
        .and_then(|f| f.sync_all())
        .map_err(|e| Error::io(format!("syncing {}", p.display()), e))
}

fn copy_range(src: &mut std::fs::File, offset: u64, len: u64, dest: &Path) -> Result<()> {
    src.seek(SeekFrom::Start(offset)).map_err(|e| Error::io("reading the recording", e))?;
    let mut out = std::fs::File::create(dest).map_err(|e| Error::io(format!("creating {}", dest.display()), e))?;
    let copied = std::io::copy(&mut Read::by_ref(src).take(len), &mut out)
        .map_err(|e| Error::io(format!("writing {}", dest.display()), e))?;
    if copied != len {
        return Err(Error::Recording("the recording ended early while cutting a clip".into()));
    }
    out.flush().map_err(|e| Error::io(format!("writing {}", dest.display()), e))
}

pub(crate) fn write_json(path: &Path, v: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(v).map_err(|e| Error::Recording(e.to_string()))?;
    kickcapture_core::util::write_atomic(path, &bytes).map_err(Error::from)
}

/// Top tokens and a sample of messages from the chat reaction to `m`.
fn chat_context(chat: &ChatSignal, m: &Moment, opts: &DetectOptions) -> (Vec<String>, Vec<String>) {
    if chat.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let from = ((m.peak + opts.chat_lag - 2.0).max(0.0) / HOP_SECONDS) as usize;
    let to = (((m.peak + opts.chat_lag + 10.0) / HOP_SECONDS) as usize).min(chat.texts.len());
    let texts: Vec<&String> = chat.texts.get(from..to).into_iter().flatten().flatten().collect();
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for t in &texts {
        let mut seen = std::collections::HashSet::new();
        for tok in tokens(t).filter(|w| is_meaningful(w) || is_hype_token(w)) {
            if seen.insert(tok.clone()) {
                *counts.entry(tok).or_default() += 1;
            }
        }
    }
    let mut top: Vec<(String, usize)> = counts.into_iter().filter(|(_, c)| *c >= 2).collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let sample = texts.iter().filter(|t| !t.trim().is_empty()).take(10).map(|t| t.chars().take(200).collect()).collect();
    (top.into_iter().take(8).map(|(t, _)| t).collect(), sample)
}
