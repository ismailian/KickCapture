//! `kickcapture clips <dir>`: find highlight moments and cut them into
//! `clips/`, for you to review before publishing anything. With `--ai`, a
//! language model reads the whole-stream transcript (made first if needed)
//! next to the chat and audio signals and picks the moments.

use std::{path::Path, process::ExitCode, time::Instant};

use anyhow::{Context, Result};
use kickcapture_clips::{ClipInfo, clips::list_clips, transcript::TRANSCRIPT_FILE};
use kickcapture_core::{
    config::Settings,
    util::{format_hms, parse_duration, secs_f64},
};
use kickcapture_pipeline::{
    clipping::{ClipJob, clip_recording},
    highlights::MomentOptions,
    is_cancelled,
};
use tokio_util::sync::CancellationToken;

use crate::{
    args::ClipsArgs,
    commands::{exit, install_ctrl_c},
    progress::CliReporter,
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
    let secs = |s: &str, what: &str| -> Result<f64> {
        Ok(parse_duration(s).with_context(|| format!("invalid {what} `{s}`"))?.as_secs_f64())
    };
    let job = ClipJob {
        ai: args.ai,
        moments: MomentOptions {
            model: args.model.clone(),
            transcribe_model: args.transcribe_model.clone(),
            reanalyze: args.reanalyze,
        },
        force: args.force,
        max: args.max,
        min_score: args.min_score,
        min_gap: secs(&args.min_gap, "--min-gap")?,
        before: secs(&args.before, "--before")?,
        after: secs(&args.after, "--after")?,
        chat_lag: secs(&args.chat_lag, "--chat-lag")?,
        ..ClipJob::new(&dir)
    };
    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());
    let started = Instant::now();
    let report = match clip_recording(&settings, &job, &CliReporter::new(), &cancel).await {
        Ok(r) => r,
        Err(e) if is_cancelled(&e) => {
            eprintln!(" Stopped. Run the same command again to continue; finished work is kept.");
            return Ok(ExitCode::from(exit::INTERRUPTED_BY_USER));
        }
        Err(e) => return Err(e),
    };
    eprintln!(
        " Analysed {} of stream in {:.1}s ({}{}).",
        format_hms(secs_f64(report.recording_seconds)),
        started.elapsed().as_secs_f64(),
        if report.chat_messages > 0 {
            format!("audio + {} chat messages", report.chat_messages)
        } else {
            "audio only: no chat.ndjson".into()
        },
        if args.ai { " + the model's picks" } else { "" }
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
