//! `kickcapture transcribe`: speech-to-text with the OpenAI API, for clips
//! or (`--full`) whole streams in chunks.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use kickcapture_clips::{
    CLIP_INFO,
    clips::list_clips,
    detect::DetectOptions,
    stream::{STREAM_TRANSCRIPT_FILE, StreamJob, StreamTranscript, TRANSCRIBE_RATE},
    transcript::{ClipTranscript, Phrase, RawTranscript, SnapOptions, TimedWord, TranscriptionJob},
};
use kickcapture_core::{
    config::Settings,
    storage::MANIFEST_FILE,
    util::{format_hms, secs_f64},
};
use kickcapture_openai::{
    Error as SttError, OpenAiClient, Request, Transcription, model_has_timestamps, wav::encode_mono_pcm16,
};
use tokio_util::sync::CancellationToken;

use crate::{
    args::TranscribeArgs,
    commands::{exit, install_ctrl_c},
    logging,
};

/// The OpenAI client from the configuration (key from `OPENAI_API_KEY`).
pub fn openai_client(settings: &Settings) -> Result<OpenAiClient> {
    let key = settings.openai.api_key().ok_or(SttError::NoApiKey)?;
    Ok(OpenAiClient::new(key, &settings.openai.api_base, settings.network.connect_timeout())?)
}

/// Model and language from the arguments, else the configuration.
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
        bail!("--language must be an ISO-639-1 code such as `en`");
    }
    Ok((model, language))
}

pub async fn transcribe_cmd(settings: Settings, args: TranscribeArgs) -> Result<ExitCode> {
    let (model, language) = model_and_language(&settings, args.model.as_deref(), args.language.as_deref())?;
    if args.full {
        return full_cmd(&settings, &args, &model, language.as_deref()).await;
    }
    let cfg = &settings.transcription;
    let clips = resolve_clips(&args.paths)?;
    let client = openai_client(&settings)?;
    let timestamps = model_has_timestamps(&model);
    let snap = timestamps && cfg.snap_to_sentences && !args.no_snap;
    // Context helps finish cut-off sentences; text-only results cannot be
    // trimmed back to the clip, so they get exactly the clip.
    let context = if timestamps { cfg.context_seconds as f64 } else { 0.0 };
    if !timestamps {
        eprintln!(
            " Note: `{model}` returns text only: no clip.srt and no sentence-aligned cuts. \
             Use --model whisper-1 for those."
        );
    }
    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());

    let (mut done, mut skipped, mut failed, mut seconds) = (0, 0, 0, 0.0);
    for clip in &clips {
        let name = clip_name(clip);
        if !args.force
            && let Ok(Some(t)) = ClipTranscript::load(clip)
        {
            eprintln!(" {name}: already transcribed ({}); --force to redo", t.model);
            skipped += 1;
            continue;
        }
        // A published clip keeps its cut: it must match the video on YouTube.
        let published = is_published(clip);
        let snap_opts =
            (snap && !published).then(|| SnapOptions { max_shift: context, max_len: DetectOptions::default().max_len });
        match transcribe_one(&client, clip, &model, language.as_deref(), context, snap_opts, &cancel).await {
            Ok((report, audio_secs)) => {
                seconds += audio_secs;
                done += 1;
                let t = &report.transcript;
                let preview: String = t.text.chars().take(70).collect();
                let more = if t.text.chars().count() > 70 { "..." } else { "" };
                eprintln!(" {name}: \"{preview}{more}\"");
                if let Some((os, oe, ns, ne)) = report.snapped {
                    eprintln!("     cut moved to sentence boundaries: start {:+.1}s, end {:+.1}s", ns - os, ne - oe);
                }
                if published && snap {
                    eprintln!("     (already published: the cut was kept as it is)");
                }
            }
            Err(e) if matches!(e.downcast_ref::<SttError>(), Some(SttError::Cancelled)) => {
                eprintln!(" Stopped. Run the same command again to continue.");
                return Ok(ExitCode::from(exit::INTERRUPTED_BY_USER));
            }
            Err(e) => {
                // A bad key or account problem affects every clip: stop.
                if matches!(e.downcast_ref::<SttError>(), Some(SttError::Unauthorized(_) | SttError::NoApiKey)) {
                    return Err(e);
                }
                eprintln!(" {name}: failed: {e:#}");
                failed += 1;
            }
        }
    }
    eprintln!(
        "\n Transcribed {done} clip(s) with {model} ({:.0} s of audio sent){}{}.",
        seconds,
        if skipped > 0 { format!(", {skipped} skipped") } else { String::new() },
        if failed > 0 { format!(", {failed} FAILED") } else { String::new() }
    );
    Ok(ExitCode::from(if failed == 0 { exit::OK } else { exit::ERROR }))
}

/// Whether a clip has a video on YouTube (its cut must then stay).
pub fn is_published(clip: &Path) -> bool {
    kickcapture_youtube::publish::published_videos(clip).map(|v| !v.is_empty()).unwrap_or(false)
}

async fn transcribe_one(
    client: &OpenAiClient,
    clip: &Path,
    model: &str,
    language: Option<&str>,
    context: f64,
    snap: Option<SnapOptions>,
    cancel: &CancellationToken,
) -> Result<(kickcapture_clips::transcript::FinishReport, f64)> {
    let dir = clip.to_path_buf();
    let job = tokio::task::spawn_blocking(move || TranscriptionJob::prepare(&dir, context)).await.context("audio task")??;
    let audio_secs = job.audio.duration();
    let wav = encode_mono_pcm16(&job.audio.samples, job.audio.sample_rate);
    let prompt = prompt_for(&job.info.channel, job.info.title.as_deref());
    let request = Request {
        model,
        audio: wav,
        file_name: "clip.wav",
        content_type: "audio/wav",
        language,
        prompt: Some(&prompt),
    };
    let t = client.transcribe(&request, cancel).await?;
    let raw = to_raw(t);
    let report = tokio::task::spawn_blocking(move || job.finish(raw, snap)).await.context("transcript task")??;
    Ok((report, audio_secs))
}

/// The API's answer as a transcript; Whisper's probable hallucinations
/// (non-speech heard as words, looping text) are dropped.
fn to_raw(t: Transcription) -> RawTranscript {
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
    }
}

/// Context for the speech recognizer: names and spelling.
fn prompt_for(channel: &str, title: Option<&str>) -> String {
    let mut prompt = format!("Livestream by {channel}");
    if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
        prompt.push_str(": ");
        prompt.extend(title.chars().take(150));
    }
    prompt
}

/// `transcribe --full <recording>...`
async fn full_cmd(settings: &Settings, args: &TranscribeArgs, model: &str, language: Option<&str>) -> Result<ExitCode> {
    for p in &args.paths {
        if !p.join(MANIFEST_FILE).is_file() {
            bail!("--full needs recording directories; {} is not one", p.display());
        }
    }
    let client = openai_client(settings)?;
    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());
    let concurrency = args.concurrency.unwrap_or(settings.transcription.concurrency).clamp(1, 8);
    for dir in &args.paths {
        match transcribe_stream(settings, &client, dir, model, language, args.force, concurrency, &cancel).await {
            Ok(t) => eprintln!(
                " {}: {} phrases, {} of speech -> {}",
                dir.display(),
                t.phrases.len(),
                format_hms(secs_f64(t.speech_seconds())),
                dir.join(STREAM_TRANSCRIPT_FILE).display()
            ),
            Err(e) if matches!(e.downcast_ref::<SttError>(), Some(SttError::Cancelled)) => {
                eprintln!(" Stopped. Run the same command again to continue; finished chunks are kept.");
                return Ok(ExitCode::from(exit::INTERRUPTED_BY_USER));
            }
            Err(e) => return Err(e),
        }
    }
    eprintln!("\n Next: find the moments with  kickcapture clips --ai {}", args.paths[0].display());
    Ok(ExitCode::from(exit::OK))
}

/// Transcribes the whole recording in `dir` in chunks (continuing an
/// interrupted run) and writes `<dir>/transcript.json`.
#[allow(clippy::too_many_arguments)]
pub async fn transcribe_stream(
    settings: &Settings,
    client: &OpenAiClient,
    dir: &Path,
    model: &str,
    language: Option<&str>,
    force: bool,
    concurrency: usize,
    cancel: &CancellationToken,
) -> Result<StreamTranscript> {
    let cfg = &settings.transcription;
    let timestamps = model_has_timestamps(model);
    let max_len = if timestamps { cfg.chunk_minutes as f64 * 60.0 } else { cfg.text_chunk_seconds as f64 };
    eprintln!(" Planning the transcription of {} ...", dir.display());
    let (d, m, l) = (dir.to_path_buf(), model.to_owned(), language.map(str::to_owned));
    let job = tokio::task::spawn_blocking(move || StreamJob::open(&d, &m, l.as_deref(), max_len, force))
        .await
        .context("plan task")??;
    let status = job.status();
    if !timestamps {
        eprintln!(
            " Note: `{model}` returns text only; each {max_len:.0}-second chunk is timed as a whole \
             (enough to find moments; no subtitles). Use whisper-1 for timestamps."
        );
    }
    if status.pending.is_empty() {
        eprintln!(" All {} chunks are transcribed already.", status.chunks);
    } else {
        eprintln!(
            " {} of {} chunks to send with {model}: {} of audio{}.",
            status.pending.len(),
            status.chunks,
            format_hms(secs_f64(status.pending_seconds)),
            if status.silent > 0 { format!(" ({} silent chunks skipped)", status.silent) } else { String::new() }
        );
    }
    let info = &job.timeline().manifest;
    let prompt = prompt_for(&info.channel, info.title.as_deref());

    let multi = MultiProgress::with_draw_target(ProgressDrawTarget::stderr_with_hz(4));
    let bar = multi.add(ProgressBar::new(status.pending_seconds.round() as u64));
    bar.set_style(
        ProgressStyle::with_template(" Transcribing [{bar:30}] {pos}/{len} s of audio, ETA {eta}")
            .unwrap_or_else(|_| ProgressStyle::default_bar())
            .progress_chars("=> "),
    );
    if !status.pending.is_empty() {
        bar.enable_steady_tick(Duration::from_millis(250));
        logging::set_active(Some(multi.clone()));
    }
    // One chunk decodes at a time (memory); several upload at once.
    let decode = Arc::new(tokio::sync::Mutex::new(()));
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
        .buffer_unordered(concurrency);
    while let Some(r) = results.next().await {
        match r {
            Ok(i) => bar.inc(job.chunk(i).duration().round() as u64),
            Err(e) => {
                let stop = matches!(
                    e.downcast_ref::<SttError>(),
                    Some(SttError::Cancelled | SttError::Unauthorized(_) | SttError::NoApiKey)
                );
                if stop {
                    fatal = Some(e);
                    break;
                }
                logging::print_line(&format!(" A chunk failed: {e:#}"));
                failures += 1;
            }
        }
    }
    drop(results);
    bar.finish_and_clear();
    logging::set_active(None);
    if let Some(e) = fatal {
        return Err(e);
    }
    if failures > 0 {
        bail!("{failures} chunk(s) failed; run the same command again to retry them (finished chunks are kept)");
    }
    let j = Arc::clone(&job);
    Ok(tokio::task::spawn_blocking(move || j.finish()).await.context("merge task")??)
}

/// Clip directories from the arguments: a clip, or a recording (its clips).
fn resolve_clips(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in paths {
        if p.join(CLIP_INFO).is_file() {
            out.push(p.clone());
        } else if p.join(MANIFEST_FILE).is_file() {
            let clips = list_clips(p)?;
            if clips.is_empty() {
                bail!("{} has no clips yet; make them with `kickcapture clips {}`", p.display(), p.display());
            }
            out.extend(clips.into_iter().map(|(dir, _)| dir));
        } else {
            bail!("{} is neither a clip (clips/NN) nor a recording directory", p.display());
        }
    }
    Ok(out)
}

fn clip_name(clip: &Path) -> String {
    let n = clip.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format!("clips/{n}")
}
