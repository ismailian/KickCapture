//! Speech-to-text: whole streams in chunks, and single clips.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use kickcapture_clips::{
    detect::DetectOptions,
    stream::{StreamJob, StreamTranscript, TRANSCRIBE_RATE},
    transcript::{FinishReport, Phrase, RawTranscript, SnapOptions, TimedWord, TranscriptionJob},
};
use kickcapture_core::{
    config::Settings,
    util::{format_hms, secs_f64},
};
use kickcapture_openai::{Error as AiError, OpenAiClient, Request, Transcription, model_has_timestamps, wav::encode_mono_pcm16};
use tokio_util::sync::CancellationToken;

use crate::Reporter;

/// Model and language: the given ones, else the configuration's.
pub fn model_and_language(
    settings: &Settings,
    model: Option<&str>,
    language: Option<&str>,
) -> Result<(String, Option<String>)> {
    let cfg = &settings.transcription;
    let model = model.map(str::to_owned).unwrap_or_else(|| cfg.model.clone());
    let language = language.map(str::to_owned).or_else(|| cfg.language.clone());
    if let Some(l) = &language
        && (l.len() != 2 || !l.bytes().all(|b| b.is_ascii_lowercase()))
    {
        bail!("the language must be an ISO-639-1 code such as `en`");
    }
    Ok((model, language))
}

/// The API's answer as a transcript; Whisper's probable hallucinations
/// (non-speech heard as words, looping text) are dropped.
pub fn to_raw(t: Transcription) -> RawTranscript {
    RawTranscript {
        model: t.model,
        language: t.language,
        text: t.text,
        phrases: t
            .segments
            .into_iter()
            .filter(|s| !s.is_probably_hallucinated())
            .map(|s| Phrase { start: s.start, end: s.end, text: s.text })
            .collect(),
        words: t.words.into_iter().map(|w| TimedWord { start: w.start, end: w.end, word: w.word }).collect(),
        timed: t.timed,
    }
}

/// Context for the speech recognizer: names and spelling.
pub fn prompt_for(channel: &str, title: Option<&str>) -> String {
    let mut prompt = format!("Livestream by {channel}");
    if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
        prompt.push_str(": ");
        prompt.extend(title.chars().take(150));
    }
    prompt
}

/// Whole-stream transcription options.
#[derive(Debug, Clone)]
pub struct StreamOptions {
    pub model: String,
    pub language: Option<String>,
    /// Start over (also needed to switch models).
    pub force: bool,
    pub concurrency: usize,
}

/// Transcribes the whole recording in `dir` in chunks (continuing an
/// interrupted run) and writes `<dir>/transcript.json`.
pub async fn transcribe_stream(
    settings: &Settings,
    client: &OpenAiClient,
    dir: &Path,
    opts: &StreamOptions,
    reporter: &dyn Reporter,
    cancel: &CancellationToken,
) -> Result<StreamTranscript> {
    let cfg = &settings.transcription;
    let model = opts.model.as_str();
    let timestamps = model_has_timestamps(model);
    // Text-only models get short chunks cut at pauses, so each chunk's text
    // is timed by the chunk: a timeline for any model.
    let max_len = if timestamps { cfg.chunk_minutes as f64 * 60.0 } else { cfg.text_chunk_seconds.min(15) as f64 };
    reporter.info(&format!("Planning the transcription of {} ...", dir.display()));
    let (d, m, l, force) = (dir.to_path_buf(), model.to_owned(), opts.language.clone(), opts.force);
    let job = tokio::task::spawn_blocking(move || StreamJob::open(&d, &m, l.as_deref(), max_len, force))
        .await
        .context("plan task")??;
    let status = job.status();
    if !timestamps {
        reporter.info(&format!(
            "Note: `{model}` returns text only; each {max_len:.0}-second chunk is timed as a whole \
             (enough to find moments; no subtitles). Use whisper-1 for timestamps."
        ));
    }
    if status.pending.is_empty() {
        reporter.info(&format!("All {} chunks are transcribed already.", status.chunks));
    } else {
        reporter.info(&format!(
            "{} of {} chunks to send with {model}: {} of audio{}.",
            status.pending.len(),
            status.chunks,
            format_hms(secs_f64(status.pending_seconds)),
            if status.silent > 0 { format!(" ({} silent chunks skipped)", status.silent) } else { String::new() }
        ));
    }
    let info = &job.timeline().manifest;
    let prompt = prompt_for(&info.channel, info.title.as_deref());
    let total = status.pending_seconds.round() as u64;
    let mut done = 0u64;
    if total > 0 {
        reporter.progress("Transcribing", 0, total, "s of audio");
    }
    // One chunk decodes at a time (memory); several upload at once.
    let decode = Arc::new(tokio::sync::Mutex::new(()));
    let language = opts.language.as_deref();
    let mut failures = 0usize;
    let mut fatal: Option<anyhow::Error> = None;
    let mut results = futures::stream::iter(status.pending.clone())
        .map(|i| {
            let (job, decode, prompt) = (Arc::clone(&job), Arc::clone(&decode), prompt.clone());
            async move {
                let wav = {
                    let _one = decode.lock().await;
                    let j = Arc::clone(&job);
                    let samples = tokio::task::spawn_blocking(move || j.audio(i)).await.context("audio task")??;
                    encode_mono_pcm16(&samples, TRANSCRIBE_RATE)
                };
                let request = Request {
                    model,
                    audio: wav,
                    file_name: "chunk.wav",
                    content_type: "audio/wav",
                    language,
                    prompt: Some(&prompt),
                };
                let t = client.transcribe(&request, cancel).await?;
                let raw = to_raw(t);
                let j = Arc::clone(&job);
                tokio::task::spawn_blocking(move || j.save(i, raw)).await.context("save task")??;
                anyhow::Ok(i)
            }
        })
        // Short pieces mean many small requests: allow more at once.
        .buffer_unordered(if timestamps { opts.concurrency.clamp(1, 8) } else { (opts.concurrency * 2).clamp(1, 12) });
    while let Some(r) = results.next().await {
        match r {
            Ok(i) => {
                done += job.chunk(i).duration().round() as u64;
                reporter.progress("Transcribing", done.min(total), total, "s of audio");
            }
            Err(e) => {
                let stop = matches!(
                    e.downcast_ref::<AiError>(),
                    Some(AiError::Cancelled | AiError::Unauthorized(_) | AiError::NoApiKey)
                );
                if stop {
                    fatal = Some(e);
                    break;
                }
                reporter.warn(&format!("A chunk failed: {e:#}"));
                failures += 1;
            }
        }
    }
    drop(results);
    reporter.step_done();
    if let Some(e) = fatal {
        return Err(e);
    }
    if failures > 0 {
        bail!("{failures} chunk(s) failed; run it again to retry them (finished chunks are kept)");
    }
    let j = Arc::clone(&job);
    let t = tokio::task::spawn_blocking(move || j.finish()).await.context("merge task")??;
    reporter.info(&format!(
        "Transcript: {} phrases, {} words; timing {}.",
        t.phrases.len(),
        t.words.len(),
        if !t.timestamps { "none" } else if t.estimated { "estimated from short pieces" } else { "from the model" }
    ));
    if t.phrases.is_empty() {
        reporter.warn("No speech was found. If there is speech, check the language setting, or try another model.");
    }
    Ok(t)
}

/// Transcribes one clip (with `context` seconds around it) and applies the
/// result; returns the report and the seconds of audio sent.
pub async fn transcribe_clip(
    client: &OpenAiClient,
    clip: &Path,
    model: &str,
    language: Option<&str>,
    context: f64,
    snap: Option<SnapOptions>,
    cancel: &CancellationToken,
) -> Result<(FinishReport, f64)> {
    let dir = clip.to_path_buf();
    let job = tokio::task::spawn_blocking(move || TranscriptionJob::prepare(&dir, context)).await.context("audio task")??;
    let audio_secs = job.audio.duration();
    let wav = encode_mono_pcm16(&job.audio.samples, job.audio.sample_rate);
    let prompt = prompt_for(&job.info.channel, job.info.title.as_deref());
    let request = Request { model, audio: wav, file_name: "clip.wav", content_type: "audio/wav", language, prompt: Some(&prompt) };
    let t = client.transcribe(&request, cancel).await?;
    let raw = to_raw(t);
    let report = tokio::task::spawn_blocking(move || job.finish(raw, snap)).await.context("transcript task")??;
    Ok((report, audio_secs))
}

/// Snapping options for a model: only timestamp models can snap.
pub fn snap_for(settings: &Settings, model: &str, no_snap: bool) -> Option<SnapOptions> {
    let t = &settings.transcription;
    (model_has_timestamps(model) && t.snap_to_sentences && !no_snap)
        .then_some(SnapOptions { max_shift: t.context_seconds as f64, max_len: DetectOptions::default().max_len })
}

/// Whether a clip has a video on YouTube (its cut must then stay).
pub fn is_published(clip: &Path) -> bool {
    kickcapture_youtube::publish::published_videos(clip).map(|v| !v.is_empty()).unwrap_or(false)
}
