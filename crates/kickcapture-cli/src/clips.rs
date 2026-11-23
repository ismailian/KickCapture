//! `kickcapture clips <dir>`: find highlight moments and cut them into
//! `clips/`, for you to review before publishing anything. With `--ai`, a
//! language model reads the whole-stream transcript (made first if needed)
//! next to the chat and audio signals and picks the moments.

use std::{path::Path, process::ExitCode, sync::Arc, time::Instant};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use kickcapture_clips::{
    ClipInfo, ClipOptions,
    ai::{self, AiMoment, Highlights, Section, SectionOptions, SectionResult, StreamContext},
    clips::{Signals, list_clips, signals},
    detect::DetectOptions,
    make_clips,
    stream::StreamTranscript,
    transcript::{SnapOptions, TRANSCRIPT_FILE},
};
use kickcapture_core::{
    config::Settings,
    storage::{MANIFEST_FILE, Manifest},
    util::{format_hms, parse_duration, secs_f64},
};
use kickcapture_openai::{Error as AiError, OpenAiClient, responses::JsonRequest};
use tokio_util::sync::CancellationToken;

use crate::{
    args::ClipsArgs,
    commands::{exit, install_ctrl_c},
    logging,
    transcribe::{model_and_language, openai_client, transcribe_stream},
};

pub async fn clips_cmd(settings: Settings, args: ClipsArgs) -> Result<ExitCode> {
    let dir = args.dir.clone();
    if args.list {
        let clips = list_clips(&dir)?;
        if clips.is_empty() {
            eprintln!(" No clips yet. Make them with: kickcapture clips {}", dir.display());
            return Ok(ExitCode::from(exit::OK));
        }
        print_table(&clips.iter().map(|(p, i)| (p.as_path(), i)).collect::<Vec<_>>());
        return Ok(ExitCode::from(exit::OK));
    }
    if dir.join(kickcapture_clips::CLIPS_DIR).exists() && !args.force {
        bail!(
            "{} already has clips (you may have reviewed them); pass --force to replace them",
            dir.display()
        );
    }
    let secs = |s: &str, what: &str| -> Result<f64> {
        Ok(parse_duration(s).with_context(|| format!("invalid {what} `{s}`"))?.as_secs_f64())
    };
    let hours = Manifest::load(&dir.join(MANIFEST_FILE)).map(|m| m.total_duration_seconds / 3600.0).unwrap_or(0.0);
    let max_clips = match args.max {
        Some(n) => n.max(1),
        None => {
            // About six per hour (more with the model's help), at least three.
            let per_hour = if args.ai { settings.highlights.clips_per_hour } else { 6.0 };
            ((hours * per_hour).ceil() as usize).max(3)
        }
    };
    let detect = DetectOptions {
        chat_lag: secs(&args.chat_lag, "--chat-lag")?,
        min_score: args.min_score.unwrap_or(DetectOptions::default().min_score).clamp(0.0, 6.0),
        max_clips,
        min_gap: secs(&args.min_gap, "--min-gap")?,
        pre: secs(&args.before, "--before")?,
        post: secs(&args.after, "--after")?,
        ..DetectOptions::default()
    };
    let t = &settings.transcription;
    let snap = t.snap_to_sentences.then_some(SnapOptions { max_shift: t.context_seconds as f64, max_len: detect.max_len });

    let ai_moments = if args.ai { Some(ai_moments(&settings, &args, &dir, &detect).await?) } else { None };
    if let Some(Err(code)) = &ai_moments {
        return Ok(*code);
    }
    let ai = ai_moments.map(|r| r.unwrap_or_default());
    let used_ai = ai.is_some();
    let opts = ClipOptions { detect, force: args.force, snap, ai };
    eprintln!(" Analysing audio and chat of {} ...", dir.display());
    let started = Instant::now();
    let d = dir.clone();
    let report = tokio::task::spawn_blocking(move || make_clips(&d, &opts)).await.context("clip task")??;
    eprintln!(
        " Analysed {} of stream in {:.1}s ({}{}).",
        format_hms(secs_f64(report.recording_seconds)),
        started.elapsed().as_secs_f64(),
        if report.chat_messages > 0 {
            format!("audio + {} chat messages", report.chat_messages)
        } else {
            "audio only: no chat.ndjson".into()
        },
        if used_ai { " + the model's picks" } else { "" }
    );
    if report.clips.is_empty() {
        eprintln!(" No moment stood out. Try a lower --min-score (e.g. 1.5).");
        return Ok(ExitCode::from(exit::OK));
    }
    print_table(&report.clips.iter().map(|(p, i)| (p.as_path(), i)).collect::<Vec<_>>());
    if report.transcribed > 0 {
        eprintln!(" {} clip(s) got transcripts and subtitles from the stream transcript.", report.transcribed);
    }
    eprintln!("\n Next: review them, render the ones you keep, then publish:");
    if report.transcribed == 0 {
        eprintln!("   kickcapture transcribe {}   (optional: transcripts and subtitles)", dir.display());
    }
    eprintln!("   kickcapture review {}", dir.display());
    eprintln!("   kickcapture render {} --approved", dir.display());
    eprintln!("   kickcapture publish {} --approved", dir.display());
    Ok(ExitCode::from(exit::OK))
}

/// The model's moments for the recording in `dir`: transcribes the stream
/// first if needed, then analyses every section not analysed before.
/// `Err(code)` when the user stopped it.
async fn ai_moments(
    settings: &Settings,
    args: &ClipsArgs,
    dir: &Path,
    detect: &DetectOptions,
) -> Result<std::result::Result<Vec<AiMoment>, ExitCode>> {
    let client = openai_client(settings)?;
    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());
    let manifest = Manifest::load(&dir.join(MANIFEST_FILE)).with_context(|| format!("{} is not a recording", dir.display()))?;

    let transcript = match StreamTranscript::load(dir)? {
        Some(t) if t.recording_id == manifest.recording_id => t,
        _ => {
            let (model, language) = model_and_language(settings, args.transcribe_model.as_deref(), None)?;
            eprintln!(" No stream transcript yet: transcribing the whole stream first ({model}).");
            match transcribe_stream(settings, &client, dir, &model, language.as_deref(), false, settings.transcription.concurrency, &cancel)
                .await
            {
                Ok(t) => t,
                Err(e) if matches!(e.downcast_ref::<AiError>(), Some(AiError::Cancelled)) => {
                    eprintln!(" Stopped. Run the same command again to continue; finished chunks are kept.");
                    return Ok(Err(ExitCode::from(exit::INTERRUPTED_BY_USER)));
                }
                Err(e) => return Err(e),
            }
        }
    };
    if transcript.phrases.is_empty() {
        eprintln!(" The transcript holds no speech; the model has nothing to read. Using audio and chat only.");
        return Ok(Ok(Vec::new()));
    }

    let d = dir.to_path_buf();
    let o = detect.clone();
    let Signals { timeline, scores, chat } =
        tokio::task::spawn_blocking(move || signals(&d, &o)).await.context("signal task")??;
    let h = &settings.highlights;
    let model = args.model.clone().unwrap_or_else(|| h.model.clone());
    let ctx = StreamContext {
        channel: manifest.channel.clone(),
        title: manifest.title.clone(),
        category: manifest.category.clone(),
        language: transcript.language.clone(),
        duration: timeline.duration,
    };
    let opts = SectionOptions { length: h.section_minutes as f64 * 60.0, ..SectionOptions::default() };
    let sections = ai::sections(&ctx, &transcript, Some(&chat), Some(&scores), opts);
    let mut saved = if args.reanalyze { None } else { Highlights::load_matching(dir, &model, &transcript, opts) }
        .unwrap_or_else(|| Highlights::new(&model, &transcript, opts));
    let mut todo: Vec<Section> = Vec::new();
    for s in sections {
        if saved.has(&s) {
            continue;
        }
        if s.speech_lines == 0 && !s.input.contains("] ~") {
            // Nothing said, nothing happened: no request.
            saved.sections.push(SectionResult { start: s.start, end: s.end, moments: Vec::new() });
        } else {
            todo.push(s);
        }
    }
    if todo.is_empty() {
        eprintln!(" The model's analysis ({model}) is up to date: {} moments.", saved.moments().len());
        return Ok(Ok(saved.moments()));
    }
    eprintln!(
        " Asking {model} about {} section(s) of {} min (transcript + chat + audio) ...",
        todo.len(),
        h.section_minutes
    );
    let instructions = Arc::new(ai::instructions(&ctx));
    let schema = Arc::new(ai::schema());
    let effort = Some(h.reasoning_effort.trim()).filter(|e| !e.is_empty()).map(str::to_owned);
    let mut results = futures::stream::iter(todo)
        .map(|section| {
            let (client, model, instructions, schema, effort) =
                (client.clone(), model.clone(), Arc::clone(&instructions), Arc::clone(&schema), effort.clone());
            let cancel = cancel.clone();
            async move {
                let r = ask(&client, &model, &instructions, &schema, effort.as_deref(), h.max_output_tokens, &section, &cancel).await;
                (section, r)
            }
        })
        .buffer_unordered(h.concurrency.max(1));
    let mut failures = 0usize;
    while let Some((section, r)) = results.next().await {
        let span = format!("{}-{}", ai::hms(section.start), ai::hms(section.end));
        match r {
            Ok((moments, usage)) => {
                saved.input_tokens += usage.input_tokens;
                saved.output_tokens += usage.output_tokens;
                let best = moments.iter().map(|m| m.score).max();
                logging::print_line(&format!(
                    " {span}: {} moment(s){}",
                    moments.len(),
                    best.map(|b| format!(", best {b}/10")).unwrap_or_default()
                ));
                saved.sections.push(SectionResult { start: section.start, end: section.end, moments });
                saved.save(dir)?;
            }
            Err(e) => match e.downcast_ref::<AiError>() {
                Some(AiError::Cancelled) => {
                    eprintln!(" Stopped. Run the same command again to continue; finished sections are kept.");
                    return Ok(Err(ExitCode::from(exit::INTERRUPTED_BY_USER)));
                }
                Some(AiError::Unauthorized(_) | AiError::NoApiKey) => return Err(e),
                Some(AiError::Refused(why)) => {
                    // Not retried: the model will refuse again. Counted as empty.
                    logging::print_line(&format!(" {span}: the model declined ({why}); no moments from it"));
                    saved.sections.push(SectionResult { start: section.start, end: section.end, moments: Vec::new() });
                    saved.save(dir)?;
                }
                _ => {
                    logging::print_line(&format!(" {span}: failed: {e:#}"));
                    failures += 1;
                }
            },
        }
    }
    if failures > 0 {
        bail!("{failures} section(s) failed; run the same command again to retry them (finished sections are kept)");
    }
    saved.sections.sort_by(|a, b| a.start.total_cmp(&b.start));
    saved.save(dir)?;
    let moments = saved.moments();
    eprintln!(
        " The model found {} moment(s) ({} input + {} output tokens in total).",
        moments.len(),
        saved.input_tokens,
        saved.output_tokens
    );
    Ok(Ok(moments))
}

#[allow(clippy::too_many_arguments)]
async fn ask(
    client: &OpenAiClient,
    model: &str,
    instructions: &str,
    schema: &serde_json::Value,
    effort: Option<&str>,
    max_output_tokens: u32,
    section: &Section,
    cancel: &CancellationToken,
) -> Result<(Vec<AiMoment>, kickcapture_openai::responses::Usage)> {
    let req = JsonRequest {
        model,
        instructions,
        input: &section.input,
        schema_name: ai::SCHEMA_NAME,
        schema,
        reasoning_effort: effort,
        max_output_tokens,
    };
    let r = client.respond_json(&req, cancel).await?;
    let answered_by = if r.model.is_empty() { model.to_owned() } else { r.model.clone() };
    Ok((ai::parse_answer(&r.value, section, &answered_by)?, r.usage))
}

fn print_table(clips: &[(&Path, &ClipInfo)]) {
    println!("\n {:<3} {:<9} {:>6} {:>5}  {:<4} {:<52} FILE", "#", "AT", "LENGTH", "SCORE", "TEXT", "WHY");
    for (path, c) in clips {
        let why: String = c.reasons().chars().take(52).collect();
        let text = if path.join(TRANSCRIPT_FILE).is_file() { "yes" } else { "-" };
        println!(
            " {:<3} {:<9} {:>5.0}s {:>5.1}  {:<4} {:<52} {}",
            format!("{:02}", c.index),
            format_hms(secs_f64(c.start)),
            c.duration,
            c.score,
            text,
            why,
            path.join(&c.file).display()
        );
    }
}
