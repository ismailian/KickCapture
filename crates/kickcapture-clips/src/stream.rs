//! Whole-stream transcription: the recording's audio in chunks, cut at quiet
//! moments, each chunk saved as soon as it is transcribed (so an interrupted
//! run continues where it stopped), then merged into `transcript.json` in
//! the recording directory, on the stream timeline.
//!
//! ```text
//! <recording>/
//!   transcript.json            the merged transcript (stream time)
//!   transcript.parts/
//!     plan.json                the chunks (model, language, bounds)
//!     0000.json 0001.json ...  one per transcribed chunk
//! ```
//!
//! The speech-to-text call itself is not made here (see `kickcapture-openai`).

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    Error, HOP_SECONDS, Result,
    audio::{loudness, mono, resample},
    clips::write_json,
    timeline::Timeline,
    transcript::{Phrase, RawTranscript, TimedWord},
};

pub const STREAM_TRANSCRIPT_FILE: &str = "transcript.json";
pub const PARTS_DIR: &str = "transcript.parts";
const PLAN_FILE: &str = "plan.json";
pub const STREAM_TRANSCRIPT_VERSION: u32 = 1;
/// Speech-to-text works on 16 kHz mono; it also keeps a 10-minute chunk
/// (19 MB as 16-bit WAV) under the API's 25 MB limit.
pub const TRANSCRIBE_RATE: u32 = 16_000;
/// A chunk whose loudest second stays below this is silence: not sent
/// (Whisper "hears" words in silence).
const SILENT_DB: f32 = -55.0;

/// `transcript.json` of a recording. Times are stream time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamTranscript {
    pub version: u32,
    pub model: String,
    pub language: Option<String>,
    pub created_at: DateTime<Utc>,
    pub recording_id: String,
    pub duration: f64,
    /// `true`: phrases and words are timed (by the model, or by short
    /// speech chunks for text-only models). `false`: long chunks only.
    pub timestamps: bool,
    /// Some times are estimates: phrases timed by their chunk, words by
    /// their length. Exact with Whisper.
    #[serde(default)]
    pub estimated: bool,
    pub chunks: Vec<(f64, f64)>,
    pub phrases: Vec<Phrase>,
    pub words: Vec<TimedWord>,
}

impl StreamTranscript {
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let p = dir.join(STREAM_TRANSCRIPT_FILE);
        match std::fs::read(&p) {
            Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|e| Error::Recording(format!("{} is damaged: {e}", p.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io(format!("reading {}", p.display()), e)),
        }
    }

    /// Phrases overlapping `[start, end)`.
    pub fn phrases_between(&self, start: f64, end: f64) -> impl Iterator<Item = &Phrase> {
        self.phrases.iter().filter(move |p| p.end > start && p.start < end)
    }

    /// Words overlapping `[start, end)`.
    pub fn words_between(&self, start: f64, end: f64) -> impl Iterator<Item = &TimedWord> {
        self.words.iter().filter(move |w| w.end > start && w.start < end)
    }

    /// Seconds of speech (sum of phrase lengths).
    pub fn speech_seconds(&self) -> f64 {
        self.phrases.iter().map(|p| (p.end - p.start).max(0.0)).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedChunk {
    pub start: f64,
    pub end: f64,
    /// Nothing audible: skipped.
    pub silent: bool,
}

impl PlannedChunk {
    pub fn duration(&self) -> f64 {
        self.end - self.start
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Plan {
    version: u32,
    recording_id: String,
    model: String,
    language: Option<String>,
    max_len: f64,
    chunks: Vec<PlannedChunk>,
}

/// One transcribed chunk (`transcript.parts/NNNN.json`). Stream time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ChunkResult {
    start: f64,
    end: f64,
    model: String,
    language: Option<String>,
    /// Phrases carry timestamps from the model.
    timed: bool,
    text: String,
    phrases: Vec<Phrase>,
    words: Vec<TimedWord>,
}

/// Splits `[0, duration)` into chunks of at most `max_len` seconds, cut at
/// the quietest second in the last 40 % of each chunk.
pub fn plan_chunks(loudness: &[f32], duration: f64, max_len: f64) -> Vec<PlannedChunk> {
    let level = |a: f64, b: f64| -> f32 {
        let (i, j) = ((a / HOP_SECONDS) as usize, ((b / HOP_SECONDS).ceil() as usize).min(loudness.len()));
        loudness.get(i..j).map_or(f32::MIN, |s| s.iter().copied().fold(f32::MIN, f32::max))
    };
    let mut out = Vec::new();
    let mut pos = 0.0;
    while duration - pos > 0.05 {
        let end = if duration - pos <= max_len {
            duration
        } else {
            // Quietest 1 s window (two bins) in [pos + 0.6 max, pos + max].
            let (from, to) = (((pos + 0.6 * max_len) / HOP_SECONDS) as usize, ((pos + max_len) / HOP_SECONDS) as usize);
            let mut best = (f32::MAX, to);
            for i in from..to.saturating_sub(1).min(loudness.len().saturating_sub(1)) {
                let e = (db_to_power(loudness[i]) + db_to_power(loudness[i + 1])) / 2.0;
                if e < best.0 {
                    best = (e, i + 1);
                }
            }
            (best.1 as f64 * HOP_SECONDS).clamp(pos + 1.0, pos + max_len)
        };
        out.push(PlannedChunk { start: pos, end, silent: level(pos, end) < SILENT_DB });
        pos = end;
    }
    out
}

fn db_to_power(db: f32) -> f32 {
    10f32.powf(db / 10.0)
}

/// A whole-stream transcription in progress.
#[derive(Debug)]
pub struct StreamJob {
    dir: PathBuf,
    timeline: Timeline,
    plan: Plan,
}

/// What [`StreamJob::open`] found.
#[derive(Debug, Clone)]
pub struct StreamStatus {
    pub chunks: usize,
    pub silent: usize,
    /// Chunks still to transcribe (indices).
    pub pending: Vec<usize>,
    /// Seconds of audio still to send.
    pub pending_seconds: f64,
}

impl StreamJob {
    /// Plans (or continues) the transcription of the recording in `dir`.
    /// A plan made for another model, language or chunk length is replaced
    /// only with `force`; `force` also starts over.
    pub fn open(dir: &Path, model: &str, language: Option<&str>, max_len: f64, force: bool) -> Result<Arc<Self>> {
        let timeline = Timeline::load(dir)?;
        let parts = dir.join(PARTS_DIR);
        let plan_path = parts.join(PLAN_FILE);
        let saved: Option<Plan> = std::fs::read(&plan_path).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let rid = &timeline.manifest.recording_id;
        let same = |p: &Plan| {
            p.recording_id == *rid && p.model == model && p.language.as_deref() == language && (p.max_len - max_len).abs() < 1e-6
        };
        let plan = match saved {
            Some(p) if !force && same(&p) => p,
            Some(p) if !force && p.recording_id == *rid => {
                return Err(Error::Recording(format!(
                    "a transcription with {} is already in progress or done here; pass --force to start over with {model}",
                    p.model
                )));
            }
            _ => {
                if parts.exists() {
                    std::fs::remove_dir_all(&parts).map_err(|e| Error::io(format!("removing {}", parts.display()), e))?;
                }
                std::fs::create_dir_all(&parts).map_err(|e| Error::io(format!("creating {}", parts.display()), e))?;
                let l = loudness(&timeline)?;
                let plan = Plan {
                    version: STREAM_TRANSCRIPT_VERSION,
                    recording_id: rid.clone(),
                    model: model.to_owned(),
                    language: language.map(str::to_owned),
                    max_len,
                    chunks: plan_chunks(&l, timeline.duration, max_len),
                };
                write_json(&plan_path, &plan)?;
                plan
            }
        };
        Ok(Arc::new(Self { dir: dir.to_path_buf(), timeline, plan }))
    }

    pub fn status(&self) -> StreamStatus {
        let pending: Vec<usize> = (0..self.plan.chunks.len()).filter(|&i| !self.plan.chunks[i].silent && !self.part(i).is_file()).collect();
        StreamStatus {
            chunks: self.plan.chunks.len(),
            silent: self.plan.chunks.iter().filter(|c| c.silent).count(),
            pending_seconds: pending.iter().map(|&i| self.plan.chunks[i].duration()).sum(),
            pending,
        }
    }

    pub fn chunk(&self, i: usize) -> &PlannedChunk {
        &self.plan.chunks[i]
    }

    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    fn part(&self, i: usize) -> PathBuf {
        self.dir.join(PARTS_DIR).join(format!("{i:04}.json"))
    }

    /// The audio of chunk `i`: 16 kHz mono samples.
    pub fn audio(&self, i: usize) -> Result<Vec<f32>> {
        let c = &self.plan.chunks[i];
        let range = self.timeline.covering(c.start, c.end).ok_or_else(|| Error::Recording("empty chunk".into()))?;
        let a = mono(&self.timeline, range)?;
        let rate = f64::from(a.sample_rate);
        let from = (((c.start - a.start) * rate).round().max(0.0) as usize).min(a.samples.len());
        let to = (((c.end - a.start) * rate).round().max(0.0) as usize).clamp(from, a.samples.len());
        Ok(resample(&a.samples[from..to], a.sample_rate, TRANSCRIBE_RATE))
    }

    /// Saves the transcription of chunk `i` (times relative to the chunk).
    /// Whisper's looping repeats are dropped.
    pub fn save(&self, i: usize, raw: RawTranscript) -> Result<()> {
        let c = &self.plan.chunks[i];
        let shift = |s: f64, e: f64| ((s + c.start).min(c.end), (e + c.start).min(c.end));
        let mut phrases: Vec<Phrase> = Vec::with_capacity(raw.phrases.len());
        let mut repeats = 0;
        for p in &raw.phrases {
            let key = normalized(&p.text);
            if phrases.last().is_some_and(|q| normalized(&q.text) == key) {
                repeats += 1;
                if repeats >= 2 {
                    continue; // the third identical line in a row is a loop
                }
            } else {
                repeats = 0;
            }
            let (s, e) = shift(p.start, p.end);
            phrases.push(Phrase { start: s, end: e, text: p.text.trim().to_owned() });
        }
        let timed = raw.timed || !phrases.is_empty();
        let words: Vec<TimedWord> = raw
            .words
            .iter()
            .map(|w| {
                let (s, e) = shift(w.start, w.end);
                TimedWord { start: s, end: e, word: w.word.clone() }
            })
            // Only words inside a kept phrase.
            .filter(|w| phrases.iter().any(|p| w.start >= p.start - 0.5 && w.end <= p.end + 0.5))
            .collect();
        if !timed && !raw.text.trim().is_empty() {
            phrases.push(Phrase { start: c.start, end: c.end, text: raw.text.trim().to_owned() });
        }
        // Words the model did not time get estimated times.
        let words = if words.is_empty() { crate::transcript::interpolate_words(&phrases) } else { words };
        let text = phrases.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join(" ");
        let result = ChunkResult {
            start: c.start,
            end: c.end,
            model: raw.model,
            language: raw.language,
            timed,
            text,
            phrases,
            words,
        };
        write_json(&self.part(i), &result)
    }

    /// Phrases and words of a saved chunk (for progress reports).
    pub fn chunk_counts(&self, i: usize) -> Option<(usize, usize, bool)> {
        let r: ChunkResult = serde_json::from_slice(&std::fs::read(self.part(i)).ok()?).ok()?;
        Some((r.phrases.len(), r.words.len(), r.timed))
    }

    /// Merges the chunks into `transcript.json`. Fails while chunks are missing.
    pub fn finish(&self) -> Result<StreamTranscript> {
        let st = self.status();
        if !st.pending.is_empty() {
            return Err(Error::Recording(format!("{} chunk(s) are not transcribed yet", st.pending.len())));
        }
        let (mut phrases, mut words, mut language) = (Vec::new(), Vec::new(), None);
        let mut all_timed = true;
        let mut any_text = false;
        for (i, c) in self.plan.chunks.iter().enumerate() {
            if c.silent {
                continue;
            }
            let p = self.part(i);
            let bytes = std::fs::read(&p).map_err(|e| Error::io(format!("reading {}", p.display()), e))?;
            let r: ChunkResult =
                serde_json::from_slice(&bytes).map_err(|e| Error::Recording(format!("{} is damaged: {e}", p.display())))?;
            all_timed &= r.timed;
            any_text |= !r.text.is_empty();
            language = language.or(r.language);
            phrases.extend(r.phrases);
            words.extend(r.words);
        }
        if !any_text {
            tracing::warn!("no speech found in the recording");
        }
        let t = StreamTranscript {
            version: STREAM_TRANSCRIPT_VERSION,
            model: self.plan.model.clone(),
            language: language.or_else(|| self.plan.language.clone()),
            created_at: Utc::now(),
            recording_id: self.plan.recording_id.clone(),
            duration: self.timeline.duration,
            // Short chunks (text-only models) time their text well enough
            // for subtitles; long ones do not.
            timestamps: all_timed || self.plan.max_len <= 15.0 + 1e-6,
            estimated: !all_timed,
            chunks: self.plan.chunks.iter().map(|c| (c.start, c.end)).collect(),
            phrases,
            words,
        };
        write_json(&self.dir.join(STREAM_TRANSCRIPT_FILE), &t)?;
        Ok(t)
    }
}

fn normalized(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_end_at_quiet_moments() {
        // 100 s at -20 dB with a quiet second at 70-71 s and silence after 150 s.
        let mut l = vec![-20f32; 400];
        l[140] = -60.0;
        l[141] = -60.0;
        for b in &mut l[300..] {
            *b = -90.0;
        }
        let c = plan_chunks(&l, 200.0, 100.0);
        assert_eq!(c.len(), 3, "{c:?}");
        assert_eq!((c[0].start, c[0].end), (0.0, 70.5));
        assert!(!c[0].silent);
        assert!((c[1].end - c[1].start) <= 100.0 && c[1].start == c[0].end);
        assert_eq!(c.last().unwrap().end, 200.0);
        assert!(c.last().unwrap().silent, "the tail is silence");
        // Exactly one chunk when the stream fits.
        assert_eq!(plan_chunks(&l[..100], 50.0, 100.0).len(), 1);
    }

    #[test]
    fn normalization_ignores_case_and_punctuation() {
        assert_eq!(normalized("Thank you."), normalized("thank you"));
        assert_ne!(normalized("a b"), normalized("a c"));
    }
}
