//! Clip transcripts: `transcript.json` and `clip.srt` next to `clip.ts`,
//! and moving cuts out to sentence boundaries.
//!
//! The speech-to-text call itself lives elsewhere (`kickcapture-openai`);
//! this module prepares the audio ([`TranscriptionJob::prepare`]) and applies
//! the result ([`TranscriptionJob::finish`]).

use std::{fmt::Write as _, ops::Range, path::Path};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    CLIP_FILE, CLIP_INFO, ClipInfo, Error, Result,
    audio::{MonoAudio, mono},
    clips::write_clip,
    stream::StreamTranscript,
    timeline::Timeline,
};

pub const TRANSCRIPT_FILE: &str = "transcript.json";
pub const SUBTITLES_FILE: &str = "clip.srt";
pub const TRANSCRIPT_VERSION: u32 = 1;

/// A phrase (sentence-ish). Times in seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Phrase {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimedWord {
    pub start: f64,
    pub end: f64,
    pub word: String,
}

/// `transcript.json`. Times are seconds from the start of `clip.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipTranscript {
    pub version: u32,
    pub model: String,
    pub language: Option<String>,
    pub created_at: DateTime<Utc>,
    pub text: String,
    /// `false` for models that return text only (no phrases / words).
    pub timestamps: bool,
    pub phrases: Vec<Phrase>,
    pub words: Vec<TimedWord>,
}

impl ClipTranscript {
    pub fn load(clip_dir: &Path) -> Result<Option<Self>> {
        let p = clip_dir.join(TRANSCRIPT_FILE);
        match std::fs::read(&p) {
            Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|e| Error::Recording(format!("{} is damaged: {e}", p.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io(format!("reading {}", p.display()), e)),
        }
    }
}

/// What the speech-to-text service returned. Times relative to the start of
/// the audio that was sent.
#[derive(Debug, Clone, Default)]
pub struct RawTranscript {
    pub model: String,
    pub language: Option<String>,
    pub text: String,
    pub phrases: Vec<Phrase>,
    pub words: Vec<TimedWord>,
    /// The service returned timing (phrases may be empty: no speech).
    pub timed: bool,
}

/// Word times estimated from phrase times, for phrases without them: each
/// word gets a share of its phrase proportional to its length (a short
/// pause after each). Good enough for captions that highlight the spoken
/// word; exact times come from Whisper.
pub fn interpolate_words(phrases: &[Phrase]) -> Vec<TimedWord> {
    let mut out = Vec::new();
    for p in phrases {
        let words: Vec<&str> = p.text.split_whitespace().collect();
        let span = (p.end - p.start).max(0.0);
        if words.is_empty() || span <= 0.0 {
            continue;
        }
        let weights: Vec<f64> = words.iter().map(|w| w.chars().count() as f64 + 1.5).collect();
        let total: f64 = weights.iter().sum();
        let mut t = p.start;
        for (w, weight) in words.iter().zip(&weights) {
            let d = span * weight / total;
            out.push(TimedWord { start: t, end: t + d * 0.9, word: (*w).to_owned() });
            t += d;
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
pub struct SnapOptions {
    /// Furthest a cut may move outwards, in seconds.
    pub max_shift: f64,
    pub max_len: f64,
}

#[derive(Debug, Clone)]
pub struct FinishReport {
    pub transcript: ClipTranscript,
    /// `(old start, old end, new start, new end)` in stream time, if the
    /// clip was re-cut.
    pub snapped: Option<(f64, f64, f64, f64)>,
}

/// One clip being transcribed.
#[derive(Debug)]
pub struct TranscriptionJob {
    clip_dir: std::path::PathBuf,
    pub info: ClipInfo,
    timeline: Timeline,
    /// The clip as first cut: snapping always starts from here, so running
    /// it again gives the same cut.
    base: Range<usize>,
    /// The clip as `clip.ts` is now.
    current: Range<usize>,
    /// The audio to send (the clip, plus context when requested).
    pub audio: MonoAudio,
}

impl TranscriptionJob {
    /// Loads the clip in `clip_dir` (`<recording>/clips/NN`) and decodes its
    /// audio, with `context` seconds around it (rounded out to segments).
    pub fn prepare(clip_dir: &Path, context: f64) -> Result<Self> {
        let mut job = Self::load(clip_dir)?;
        let (timeline, base, current) = (&job.timeline, &job.base, &job.current);
        // Text-only results cannot be trimmed, so they get exactly the clip.
        let window = if context > 0.0 {
            let (s, e) = (timeline.spans[base.start].start, timeline.spans[base.end - 1].end());
            let w = timeline.covering((s - context).max(0.0), (e + context).min(timeline.duration)).unwrap_or(base.clone());
            w.start.min(current.start)..w.end.max(current.end)
        } else {
            current.clone()
        };
        job.audio = mono(timeline, window)?;
        Ok(job)
    }

    /// Gives the clip its part of a whole-stream transcript (no audio is
    /// decoded and nothing is sent anywhere): `transcript.json`, `clip.srt`
    /// and, with `snap`, sentence-aligned cuts.
    pub fn from_stream(clip_dir: &Path, stream: &StreamTranscript, snap: Option<SnapOptions>) -> Result<FinishReport> {
        if !stream.timestamps {
            return Err(Error::Recording("the stream transcript has no timestamps (text-only model)".into()));
        }
        let job = Self::load(clip_dir)?;
        if stream.recording_id != job.info.recording_id {
            return Err(Error::Recording("the transcript belongs to another recording".into()));
        }
        let (s, e) = (job.info.start.min(job.info.original.map_or(f64::MAX, |o| o.0)), job.info.end.max(job.info.original.map_or(0.0, |o| o.1)));
        let (from, to) = (s - 120.0, e + 120.0);
        let raw = RawTranscript {
            model: stream.model.clone(),
            language: stream.language.clone(),
            text: String::new(),
            phrases: stream.phrases_between(from, to).cloned().collect(),
            words: stream.words_between(from, to).cloned().collect(),
            timed: true,
        };
        // Times are already stream time: the empty audio starts at 0.
        job.finish(raw, snap)
    }

    /// The clip and its recording, without audio.
    fn load(clip_dir: &Path) -> Result<Self> {
        if !clip_dir.join(CLIP_INFO).is_file() {
            return Err(Error::Recording(format!("{} is not a clip (no {CLIP_INFO})", clip_dir.display())));
        }
        let info = ClipInfo::load(clip_dir)?;
        let recording = clip_dir
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| Error::Recording("a clip must be inside <recording>/clips/".into()))?;
        let timeline = Timeline::load(recording)?;
        if timeline.manifest.recording_id != info.recording_id {
            return Err(Error::Recording("the clip does not belong to this recording".into()));
        }
        let current = span_range(&timeline, &info)?;
        let base = match info.original {
            Some((s, e)) => timeline.covering(s, e).unwrap_or_else(|| current.clone()),
            None => current.clone(),
        };
        let audio = MonoAudio { samples: Vec::new(), sample_rate: 1, start: 0.0 };
        Ok(Self { clip_dir: clip_dir.to_path_buf(), info, timeline, base, current, audio })
    }

    /// Applies a transcription: optionally re-cuts the clip to sentence
    /// boundaries, then writes `transcript.json` (and `clip.srt` when the
    /// model returned timestamps).
    pub fn finish(mut self, raw: RawTranscript, snap: Option<SnapOptions>) -> Result<FinishReport> {
        let offset = self.audio.start;
        let phrases: Vec<Phrase> =
            raw.phrases.iter().map(|p| Phrase { start: p.start + offset, end: p.end + offset, text: p.text.clone() }).collect();
        let mut words: Vec<TimedWord> =
            raw.words.iter().map(|w| TimedWord { start: w.start + offset, end: w.end + offset, word: w.word.clone() }).collect();
        let timestamps = raw.timed || !phrases.is_empty();
        if timestamps && words.is_empty() {
            words = interpolate_words(&phrases);
        }

        let bounds = |r: &Range<usize>| (self.timeline.spans[r.start].start, self.timeline.spans[r.end - 1].end());
        let (base_s, base_e) = bounds(&self.base);
        // Without snapping (or timestamps) the clip stays as it is.
        let mut target = self.current.clone();
        if let (Some(opts), true) = (snap, timestamps) {
            let (s, e) = snap_bounds(base_s, base_e, &phrases, opts);
            target = self.base.clone();
            if let Some(r) = self.timeline.covering(s, e) {
                // Only ever widen, and never past the length limit.
                let r = r.start.min(self.base.start)..r.end.max(self.base.end);
                let (rs, re) = bounds(&r);
                if re - rs <= opts.max_len + 1e-6 {
                    target = r;
                }
            }
        }
        if target != self.current {
            write_clip(&self.timeline, target.clone(), &self.clip_dir.join(CLIP_FILE))?;
            let (ns, ne) = bounds(&target);
            let i = &mut self.info;
            i.original = (target != self.base).then_some((base_s, base_e));
            i.start = ns;
            i.end = ne;
            i.duration = ne - ns;
            i.wall_start = self.timeline.spans[target.start].wall;
            i.segments = self.timeline.spans[target.clone()].iter().map(|s| s.key).collect();
            crate::clips::write_json(&self.clip_dir.join(CLIP_INFO), &self.info)?;
            self.current = target;
        }
        let snapped = (self.current != self.base).then(|| {
            let (ns, ne) = bounds(&self.current);
            (base_s, base_e, ns, ne)
        });

        let (cs, ce) = (self.info.start, self.info.end);
        let transcript = ClipTranscript {
            version: TRANSCRIPT_VERSION,
            model: raw.model,
            language: raw.language,
            created_at: Utc::now(),
            text: if timestamps { joined_text(&phrases, cs, ce) } else { raw.text.trim().to_owned() },
            timestamps,
            phrases: rebase(&phrases, cs, ce, |p| (p.start, p.end), |p, s, e| Phrase { start: s, end: e, text: p.text.clone() }),
            words: rebase(&words, cs, ce, |w| (w.start, w.end), |w, s, e| TimedWord { start: s, end: e, word: w.word.clone() }),
        };
        crate::clips::write_json(&self.clip_dir.join(TRANSCRIPT_FILE), &transcript)?;
        let srt = self.clip_dir.join(SUBTITLES_FILE);
        if timestamps {
            kickcapture_core::util::write_atomic(&srt, to_srt(&transcript.phrases).as_bytes())?;
        } else if srt.exists() {
            // A stale file from an earlier model would no longer match.
            let _ = std::fs::remove_file(&srt);
        }
        Ok(FinishReport { transcript, snapped })
    }
}

fn span_range(timeline: &Timeline, info: &ClipInfo) -> Result<Range<usize>> {
    let (Some(first), Some(last)) = (info.segments.first(), info.segments.last()) else {
        return Err(Error::Recording("the clip lists no segments".into()));
    };
    let find = |k: &(u32, u64)| timeline.spans.iter().position(|s| s.key == *k);
    match (find(first), find(last)) {
        (Some(a), Some(b)) if a <= b => Ok(a..b + 1),
        _ => Err(Error::Recording("the clip's segments are not in the recording".into())),
    }
}

/// New `(start, end)` stream times so neither cut lands inside a phrase.
/// Cuts only move outwards, by at most `max_shift`, and the result stays
/// within `max_len` (the end gives way first: the setup matters more).
pub fn snap_bounds(start: f64, end: f64, phrases: &[Phrase], opts: SnapOptions) -> (f64, f64) {
    // A cut "inside" a phrase leaves at least 0.3 s of it on both sides.
    const MARGIN: f64 = 0.3;
    let mut s = start;
    let mut e = end;
    if let Some(p) = phrases.iter().find(|p| p.start + MARGIN < start && start < p.end - MARGIN)
        && start - p.start <= opts.max_shift
    {
        s = (p.start - 0.2).max(0.0);
    }
    if let Some(p) = phrases.iter().find(|p| p.start + MARGIN < end && end < p.end - MARGIN)
        && p.end - end <= opts.max_shift
    {
        e = p.end + 0.3;
    }
    if e - s > opts.max_len {
        e = end;
    }
    if e - s > opts.max_len {
        s = start;
    }
    (s, e)
}

/// Items overlapping `[start, end)`, clamped and shifted to clip time.
fn rebase<T, U>(
    items: &[T],
    start: f64,
    end: f64,
    span: impl Fn(&T) -> (f64, f64),
    make: impl Fn(&T, f64, f64) -> U,
) -> Vec<U> {
    items
        .iter()
        .filter(|i| {
            let (a, b) = span(i);
            b > start + 0.05 && a < end - 0.05
        })
        .map(|i| {
            let (a, b) = span(i);
            make(i, (a.max(start) - start).max(0.0), (b.min(end) - start).max(0.0))
        })
        .collect()
}

fn joined_text(phrases: &[Phrase], start: f64, end: f64) -> String {
    phrases
        .iter()
        .filter(|p| p.end > start + 0.05 && p.start < end - 0.05)
        .map(|p| p.text.trim())
        .collect::<Vec<_>>()
        .join(" ")
}

/// SubRip subtitles, one cue per phrase, lines wrapped at 42 characters.
pub fn to_srt(phrases: &[Phrase]) -> String {
    let mut out = String::new();
    for (i, p) in phrases.iter().filter(|p| p.end > p.start && !p.text.trim().is_empty()).enumerate() {
        let _ = writeln!(out, "{}\n{} --> {}\n{}\n", i + 1, srt_time(p.start), srt_time(p.end), wrap(p.text.trim(), 42));
    }
    out
}

fn srt_time(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60, ms % 1000)
}

fn wrap(text: &str, width: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(l) if l.chars().count() + 1 + word.chars().count() <= width => {
                l.push(' ');
                l.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(start: f64, end: f64, text: &str) -> Phrase {
        Phrase { start, end, text: text.into() }
    }

    const OPTS: SnapOptions = SnapOptions { max_shift: 8.0, max_len: 60.0 };

    #[test]
    fn cuts_move_out_of_sentences() {
        let phrases = [p(95.0, 101.5, "so I walk in and"), p(101.5, 118.0, "middle"), p(118.0, 123.0, "and he just leaves!")];
        // Start at 100 cuts "so I walk in" -> 94.8; end at 120 cuts the last one -> 123.3.
        let (s, e) = snap_bounds(100.0, 120.0, &phrases, OPTS);
        assert!((s - 94.8).abs() < 1e-9 && (e - 123.3).abs() < 1e-9, "{s} {e}");
    }

    #[test]
    fn cuts_between_phrases_stay() {
        let phrases = [p(90.0, 99.9, "a"), p(100.1, 110.0, "b"), p(120.0, 125.0, "c")];
        assert_eq!(snap_bounds(100.0, 115.0, &phrases, OPTS), (100.0, 115.0));
        // Inside the margin at a phrase edge also counts as between.
        assert_eq!(snap_bounds(100.0, 120.2, &phrases, OPTS), (100.0, 120.2));
    }

    #[test]
    fn shifts_and_length_are_bounded() {
        let long = [p(70.0, 101.0, "a very long monologue"), p(119.0, 150.0, "another")];
        // The phrases start / end too far away: nothing moves.
        assert_eq!(snap_bounds(100.0, 120.0, &long, OPTS), (100.0, 120.0));
        // Room for the start but not the end.
        let phrases = [p(96.0, 101.0, "a"), p(150.0, 156.0, "b")];
        let tight = SnapOptions { max_shift: 8.0, max_len: 59.0 };
        let (s, e) = snap_bounds(100.0, 154.0, &phrases, tight);
        assert_eq!((s, e), (95.8, 154.0), "the end gives way, the setup stays");
        let tighter = SnapOptions { max_shift: 8.0, max_len: 55.0 };
        assert_eq!(snap_bounds(100.0, 154.0, &phrases, tighter), (100.0, 154.0));
    }

    #[test]
    fn word_times_are_estimated_inside_phrases() {
        let w = interpolate_words(&[p(10.0, 12.0, "no way"), p(20.0, 20.0, "empty span"), p(30.0, 33.0, "a longer word")]);
        assert_eq!(w.len(), 5);
        assert_eq!(w[0].start, 10.0);
        assert!(w[1].end <= 12.0 && w[1].start > w[0].end - 1e-9);
        assert_eq!(w[2].word, "a");
        assert!(w[4].end <= 33.0 && (w[4].end - w[4].start) > (w[2].end - w[2].start), "longer words last longer");
    }

    #[test]
    fn rebase_and_subtitles() {
        let phrases = [p(98.0, 101.0, "before"), p(101.0, 103.5, "No way, that's actually insane chat look at this"), p(130.0, 131.0, "after")];
        let r = rebase(&phrases, 100.0, 120.0, |x| (x.start, x.end), |x, s, e| Phrase { start: s, end: e, text: x.text.clone() });
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].start, r[0].end), (0.0, 1.0));
        assert_eq!((r[1].start, r[1].end), (1.0, 3.5));
        let srt = to_srt(&r);
        assert!(srt.starts_with("1\n00:00:00,000 --> 00:00:01,000\nbefore\n\n2\n00:00:01,000 --> 00:00:03,500\n"), "{srt}");
        assert!(srt.lines().all(|l| l.chars().count() <= 42), "{srt}");
        assert_eq!(srt_time(3725.0456), "01:02:05,046");
    }
}
