//! The language model's moments for a recording: the whole-stream
//! transcript (made first if needed) plus chat and audio, in sections,
//! answers cached in `highlights.json`.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use kickcapture_clips::{
    ai::{self, AiMoment, Highlights, Section, SectionOptions, SectionResult, StreamContext},
    clips::{Signals, signals},
    detect::DetectOptions,
    stream::StreamTranscript,
};
use kickcapture_core::{
    config::Settings,
    storage::{MANIFEST_FILE, Manifest},
};
use kickcapture_openai::{
    Error as AiError, OpenAiClient,
    responses::{JsonRequest, Usage},
};
use tokio_util::sync::CancellationToken;

use crate::{
    Reporter,
    transcribe::{StreamOptions, model_and_language, transcribe_stream},
};

#[derive(Debug, Clone, Default)]
pub struct MomentOptions {
    /// The language model (default: `highlights.model`).
    pub model: Option<String>,
    /// Transcription model when the stream still needs a transcript.
    pub transcribe_model: Option<String>,
    /// Ask again instead of reusing saved answers.
    pub reanalyze: bool,
}

/// What the analysis found.
#[derive(Debug, Clone)]
pub struct MomentReport {
    pub moments: Vec<AiMoment>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// The model's moments for the recording in `dir`.
pub async fn find_moments(
    settings: &Settings,
    client: &OpenAiClient,
    dir: &Path,
    opts: &MomentOptions,
    detect: &DetectOptions,
    reporter: &dyn Reporter,
    cancel: &CancellationToken,
) -> Result<MomentReport> {
    let manifest = Manifest::load(&dir.join(MANIFEST_FILE)).with_context(|| format!("{} is not a recording", dir.display()))?;
    let transcript = match StreamTranscript::load(dir)? {
        Some(t) if t.recording_id == manifest.recording_id => t,
        _ => {
            let (model, language) = model_and_language(settings, opts.transcribe_model.as_deref(), None)?;
            reporter.info(&format!("No stream transcript yet: transcribing the whole stream first ({model})."));
            let so = StreamOptions { model, language, force: false, concurrency: settings.transcription.concurrency };
            transcribe_stream(settings, client, dir, &so, reporter, cancel).await?
        }
    };
    if transcript.phrases.is_empty() {
        reporter.info("The transcript holds no speech; the model has nothing to read. Using audio and chat only.");
        return Ok(MomentReport { moments: Vec::new(), input_tokens: 0, output_tokens: 0 });
    }

    let d = dir.to_path_buf();
    let o = detect.clone();
    let Signals { timeline, scores, chat } = tokio::task::spawn_blocking(move || signals(&d, &o)).await.context("signal task")??;
    let h = &settings.highlights;
    let model = opts.model.clone().unwrap_or_else(|| h.model.clone());
    let ctx = StreamContext {
        channel: manifest.channel.clone(),
        title: manifest.title.clone(),
        category: manifest.category.clone(),
        language: transcript.language.clone(),
        duration: timeline.duration,
    };
    let sopts = SectionOptions { length: h.section_minutes as f64 * 60.0, ..SectionOptions::default() };
    let sections = ai::sections(&ctx, &transcript, Some(&chat), Some(&scores), sopts);
    let mut saved = if opts.reanalyze { None } else { Highlights::load_matching(dir, &model, &transcript, sopts) }
        .unwrap_or_else(|| Highlights::new(&model, &transcript, sopts));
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
    let report = |s: &Highlights| MomentReport { moments: s.moments(), input_tokens: s.input_tokens, output_tokens: s.output_tokens };
    if todo.is_empty() {
        reporter.info(&format!("The model's analysis ({model}) is up to date: {} moments.", saved.moments().len()));
        return Ok(report(&saved));
    }
    reporter.info(&format!(
        "Asking {model} about {} section(s) of {} min (transcript + chat + audio) ...",
        todo.len(),
        h.section_minutes
    ));
    let total = todo.len() as u64;
    reporter.progress("Finding moments", 0, total, "sections");
    let instructions = Arc::new(ai::instructions(&ctx));
    let schema = Arc::new(ai::schema());
    let effort = Some(h.reasoning_effort.trim()).filter(|e| !e.is_empty()).map(str::to_owned);
    let mut results = futures::stream::iter(todo)
        .map(|section| {
            let (model, instructions, schema, effort) = (model.clone(), Arc::clone(&instructions), Arc::clone(&schema), effort.clone());
            async move {
                let r = ask(client, &model, &instructions, &schema, effort.as_deref(), h.max_output_tokens, &section, cancel).await;
                (section, r)
            }
        })
        .buffer_unordered(h.concurrency.max(1));
    let (mut failures, mut done) = (0usize, 0u64);
    while let Some((section, r)) = results.next().await {
        let span = format!("{}-{}", ai::hms(section.start), ai::hms(section.end));
        done += 1;
        reporter.progress("Finding moments", done, total, "sections");
        match r {
            Ok((moments, usage)) => {
                saved.input_tokens += usage.input_tokens;
                saved.output_tokens += usage.output_tokens;
                let best = moments.iter().map(|m| m.score).max();
                reporter.info(&format!(
                    "{span}: {} moment(s){}",
                    moments.len(),
                    best.map(|b| format!(", best {b}/10")).unwrap_or_default()
                ));
                saved.sections.push(SectionResult { start: section.start, end: section.end, moments });
                saved.save(dir)?;
            }
            Err(e) => match e.downcast_ref::<AiError>() {
                Some(AiError::Cancelled | AiError::Unauthorized(_) | AiError::NoApiKey) => {
                    reporter.step_done();
                    return Err(e);
                }
                Some(AiError::Refused(why)) => {
                    // Not retried: the model would refuse again. Counted as empty.
                    reporter.warn(&format!("{span}: the model declined ({why}); no moments from it"));
                    saved.sections.push(SectionResult { start: section.start, end: section.end, moments: Vec::new() });
                    saved.save(dir)?;
                }
                _ => {
                    reporter.warn(&format!("{span}: failed: {e:#}"));
                    failures += 1;
                }
            },
        }
    }
    reporter.step_done();
    if failures > 0 {
        bail!("{failures} section(s) failed; run it again to retry them (finished sections are kept)");
    }
    saved.sections.sort_by(|a, b| a.start.total_cmp(&b.start));
    saved.save(dir)?;
    let r = report(&saved);
    reporter.info(&format!(
        "The model found {} moment(s) ({} input + {} output tokens in total).",
        r.moments.len(),
        r.input_tokens,
        r.output_tokens
    ));
    Ok(r)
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
) -> Result<(Vec<AiMoment>, Usage)> {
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
