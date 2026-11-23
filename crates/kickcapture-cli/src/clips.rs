//! `kickcapture clips <dir>`: find highlight moments and cut them into
//! `clips/`, for you to review before publishing anything.

use std::{path::Path, process::ExitCode, time::Instant};

use anyhow::{Context, Result};
use kickcapture_clips::{
    ClipInfo, ClipOptions,
    clips::list_clips,
    detect::DetectOptions,
    make_clips,
    transcript::{SnapOptions, TRANSCRIPT_FILE},
};
use kickcapture_core::{
    config::Settings,
    storage::{MANIFEST_FILE, Manifest},
    util::{format_hms, parse_duration, secs_f64},
};

use crate::{args::ClipsArgs, commands::exit};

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
    let max_clips = match args.max {
        Some(n) => n.max(1),
        None => {
            // About six per hour, at least three.
            let hours = Manifest::load(&dir.join(MANIFEST_FILE)).map(|m| m.total_duration_seconds / 3600.0).unwrap_or(0.0);
            ((hours * 6.0).ceil() as usize).max(3)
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
    let opts = ClipOptions { detect, force: args.force, snap };
    eprintln!(" Analysing audio and chat of {} ...", dir.display());
    let started = Instant::now();
    let d = dir.clone();
    let report = tokio::task::spawn_blocking(move || make_clips(&d, &opts)).await.context("clip task")??;
    eprintln!(
        " Analysed {} of stream in {:.1}s ({}).",
        format_hms(secs_f64(report.recording_seconds)),
        started.elapsed().as_secs_f64(),
        if report.chat_messages > 0 {
            format!("audio + {} chat messages", report.chat_messages)
        } else {
            "audio only: no chat.ndjson".into()
        }
    );
    if report.clips.is_empty() {
        eprintln!(" No moment stood out. Try a lower --min-score (e.g. 1.5).");
        return Ok(ExitCode::from(exit::OK));
    }
    print_table(&report.clips.iter().map(|(p, i)| (p.as_path(), i)).collect::<Vec<_>>());
    if report.transcribed > 0 {
        eprintln!(" {} clip(s) got transcripts and subtitles from the stream transcript.", report.transcribed);
    }
    eprintln!("\n Next: review them, then publish the ones you want:");
    if report.transcribed == 0 {
        eprintln!("   kickcapture transcribe {}   (optional: transcripts and subtitles)", dir.display());
    }
    eprintln!("   kickcapture publish {}", report.clips[0].0.display());
    Ok(ExitCode::from(exit::OK))
}

fn print_table(clips: &[(&Path, &ClipInfo)]) {
    println!("\n {:<3} {:<9} {:>6} {:>5}  {:<4} {:<44} FILE", "#", "AT", "LENGTH", "SCORE", "TEXT", "WHY");
    for (path, c) in clips {
        let why: String = c.reasons().chars().take(44).collect();
        let text = if path.join(TRANSCRIPT_FILE).is_file() { "yes" } else { "-" };
        println!(
            " {:<3} {:<9} {:>5.0}s {:>5.1}  {:<4} {:<44} {}",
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
