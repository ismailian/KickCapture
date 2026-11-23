//! `kickcapture transcribe`: speech-to-text with the OpenAI API, for clips
//! or (`--full`) whole streams in chunks.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Result, bail};
use kickcapture_clips::{CLIP_INFO, clips::list_clips, stream::STREAM_TRANSCRIPT_FILE, transcript::ClipTranscript};
use kickcapture_core::{
    config::Settings,
    storage::MANIFEST_FILE,
    util::{format_hms, secs_f64},
};
use kickcapture_openai::{Error as SttError, model_has_timestamps};
use kickcapture_pipeline::{
    is_cancelled, openai_client,
    transcribe::{StreamOptions, is_published, model_and_language, snap_for, transcribe_clip, transcribe_stream},
};
use tokio_util::sync::CancellationToken;

use crate::{
    args::TranscribeArgs,
    commands::{exit, install_ctrl_c},
    progress::CliReporter,
};

pub async fn transcribe_cmd(settings: Settings, args: TranscribeArgs) -> Result<ExitCode> {
    let (model, language) = model_and_language(&settings, args.model.as_deref(), args.language.as_deref())?;
    if args.full {
        return full_cmd(&settings, &args, &model, language.as_deref()).await;
    }
    let cfg = &settings.transcription;
    let clips = resolve_clips(&args.paths)?;
    let client = openai_client(&settings)?;
    let timestamps = model_has_timestamps(&model);
    let snap = snap_for(&settings, &model, args.no_snap);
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
        let snap_opts = snap.filter(|_| !published);
        match transcribe_clip(&client, clip, &model, language.as_deref(), context, snap_opts, &cancel).await {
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
                if published && snap.is_some() {
                    eprintln!("     (already published: the cut was kept as it is)");
                }
            }
            Err(e) if is_cancelled(&e) => {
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
    let opts = StreamOptions {
        model: model.to_owned(),
        language: language.map(str::to_owned),
        force: args.force,
        concurrency: args.concurrency.unwrap_or(settings.transcription.concurrency).clamp(1, 8),
    };
    let reporter = CliReporter::new();
    for dir in &args.paths {
        match transcribe_stream(settings, &client, dir, &opts, &reporter, &cancel).await {
            Ok(t) => eprintln!(
                " {}: {} phrases, {} of speech -> {}",
                dir.display(),
                t.phrases.len(),
                format_hms(secs_f64(t.speech_seconds())),
                dir.join(STREAM_TRANSCRIPT_FILE).display()
            ),
            Err(e) if is_cancelled(&e) => {
                eprintln!(" Stopped. Run the same command again to continue; finished chunks are kept.");
                return Ok(ExitCode::from(exit::INTERRUPTED_BY_USER));
            }
            Err(e) => return Err(e),
        }
    }
    eprintln!("\n Next: find the moments with  kickcapture clips --ai {}", args.paths[0].display());
    Ok(ExitCode::from(exit::OK))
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
