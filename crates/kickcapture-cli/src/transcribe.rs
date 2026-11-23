//! `kickcapture transcribe`: speech-to-text for clips with the OpenAI API.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, bail};
use kickcapture_clips::{
    CLIP_INFO,
    clips::list_clips,
    detect::DetectOptions,
    transcript::{ClipTranscript, Phrase, RawTranscript, SnapOptions, TimedWord, TranscriptionJob},
};
use kickcapture_core::{config::Settings, storage::MANIFEST_FILE};
use kickcapture_transcribe::{Error as SttError, OpenAiClient, Request, model_has_timestamps, wav::encode_mono_pcm16};
use tokio_util::sync::CancellationToken;

use crate::{
    args::TranscribeArgs,
    commands::{exit, install_ctrl_c},
};

pub async fn transcribe_cmd(settings: Settings, args: TranscribeArgs) -> Result<ExitCode> {
    let cfg = &settings.transcription;
    let model = args.model.clone().unwrap_or_else(|| cfg.model.clone());
    let language = args.language.clone().or_else(|| cfg.language.clone());
    if let Some(l) = &language
        && (l.len() != 2 || !l.bytes().all(|b| b.is_ascii_lowercase()))
    {
        bail!("--language must be an ISO-639-1 code such as `en`");
    }
    let clips = resolve_clips(&args.paths)?;
    let key = cfg.api_key().ok_or(SttError::NoApiKey)?;
    let client = OpenAiClient::new(key, &cfg.api_base, settings.network.connect_timeout())?;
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
        let published = kickcapture_youtube::publish::published_videos(clip).map(|v| !v.is_empty()).unwrap_or(false);
        let snap_opts = (snap && !published).then(|| SnapOptions { max_shift: context, max_len: DetectOptions::default().max_len });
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
    let mut prompt = format!("Livestream by {}", job.info.channel);
    if let Some(title) = job.info.title.as_deref().filter(|t| !t.trim().is_empty()) {
        prompt.push_str(": ");
        prompt.extend(title.chars().take(150));
    }
    let request = Request {
        model,
        audio: wav,
        file_name: "clip.wav",
        content_type: "audio/wav",
        language,
        prompt: Some(&prompt),
    };
    let t = client.transcribe(&request, cancel).await?;
    let raw = RawTranscript {
        model: t.model,
        language: t.language,
        text: t.text,
        // Whisper marks probable non-speech (music, noise) itself.
        phrases: t
            .segments
            .into_iter()
            .filter(|s| s.no_speech_prob.is_none_or(|p| p < 0.8))
            .map(|s| Phrase { start: s.start, end: s.end, text: s.text })
            .collect(),
        words: t.words.into_iter().map(|w| TimedWord { start: w.start, end: w.end, word: w.word }).collect(),
    };
    let report = tokio::task::spawn_blocking(move || job.finish(raw, snap)).await.context("transcript task")??;
    Ok((report, audio_secs))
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
