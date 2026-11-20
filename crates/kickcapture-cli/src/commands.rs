//! Command implementations.

use std::{path::PathBuf, process::ExitCode, sync::Arc};

use anyhow::{Context, Result, bail};
use kickcapture_core::{
    Error,
    config::Settings,
    http::HttpClient,
    inspect::{InspectReport, inspect},
    monitor::Metrics,
    recorder::{EndReason, RecordOptions, Recorder, RecordingReport, RecordingStatus},
    recovery::{RecoveredSession, load_session, verify},
    resolver::{StreamResolver, resolver_for_input},
    util::{format_bytes, format_hms, parse_duration, parse_size, secs_f64},
};
use tokio_util::sync::CancellationToken;

use crate::{
    args::{ConfigCommand, InspectArgs, RecordArgs, RecordingFlags, RecoverArgs, SourceArgs},
    logging, ui,
    youtube::AutoUpload,
};

/// Process exit codes.
pub mod exit {
    pub const OK: u8 = 0;
    pub const ERROR: u8 = 1;
    /// Finished, but the recording is incomplete (gaps / interrupted).
    pub const INCOMPLETE: u8 = 2;
    pub const OFFLINE: u8 = 3;
    /// The recording is fine but publishing it to YouTube failed.
    pub const UPLOAD_FAILED: u8 = 4;
    pub const INTERRUPTED_BY_USER: u8 = 130;
}

fn exit_code_for(report: &RecordingReport) -> u8 {
    match report.status {
        RecordingStatus::Completed => exit::OK,
        RecordingStatus::Failed => exit::ERROR,
        _ => exit::INCOMPLETE,
    }
}

fn exit_for(report: &RecordingReport) -> ExitCode {
    ExitCode::from(exit_code_for(report))
}

/// Resolves on the next stop request: Ctrl+C everywhere, plus SIGTERM and
/// SIGHUP on Unix (service managers, closed terminals).
async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut hup)) = (signal(SignalKind::terminate()), signal(SignalKind::hangup())) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
            _ = hup.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// First stop request: graceful stop. Second: immediate exit (the journal
/// is crash-safe, `recover` can finish the job).
pub fn install_ctrl_c(cancel: CancellationToken) {
    tokio::spawn(async move {
        stop_signal().await;
        logging::print_line(" Stopping gracefully (finishing in-flight segments)... press Ctrl+C again to force quit.");
        cancel.cancel();
        stop_signal().await;
        logging::print_line(" Forced exit. Run `kickcapture recover <dir>` to finalize the recording.");
        std::process::exit(i32::from(exit::INTERRUPTED_BY_USER));
    });
}

/// Applies `record`/`watch` flags on top of the configuration and builds the
/// per-recording options.
pub fn apply_flags(settings: &mut Settings, flags: &RecordingFlags) -> Result<RecordOptions> {
    if let Some(dir) = &flags.output {
        settings.general.output_directory.clone_from(dir);
    }
    if let Some(n) = flags.concurrency {
        settings.recording.segment_concurrency = n;
    }
    if flags.low_latency {
        settings.recording.low_latency = true;
    }
    if let Some(n) = flags.live_edge {
        settings.recording.live_edge = Some(n);
    }
    if let Some(s) = &flags.min_free_space {
        settings.storage.min_free_space.clone_from(s);
    }
    if flags.delete_segments {
        settings.storage.preserve_segments = false;
    }
    settings.validate()?;
    Ok(RecordOptions {
        quality: flags.quality.clone().unwrap_or_else(|| settings.recording.default_quality.clone()),
        output_dir: settings.general.output_directory.clone(),
        max_duration: flags.duration.as_deref().map(parse_duration).transpose()?,
        max_size: flags.max_size.as_deref().map(parse_size).transpose()?,
        assemble: !flags.no_assemble,
        continue_after: None,
    })
}

fn friendly(e: Error) -> anyhow::Error {
    match &e {
        Error::ChannelOffline(c) => anyhow::anyhow!("channel `{c}` is not live right now"),
        Error::ChannelNotFound(c) => anyhow::anyhow!("channel `{c}` does not exist on Kick"),
        _ => anyhow::Error::new(e),
    }
}

pub fn is_offline(e: &Error) -> bool {
    matches!(e, Error::ChannelOffline(_) | Error::ChannelNotFound(_))
}

pub async fn record(
    settings: Settings,
    args: RecordArgs,
    show_banner: bool,
    config_path: Option<PathBuf>,
) -> Result<ExitCode> {
    let mut settings = settings;
    let opts = apply_flags(&mut settings, &args.flags)?;
    let upload = AutoUpload::prepare(&settings, config_path.as_deref(), args.flags.upload).await?;
    if show_banner {
        ui::banner();
    }
    let http = HttpClient::new(&settings.network)?;
    let resolver = resolver_for_input(&args.source.source, http.clone())?;
    let recorder = Recorder::new(settings, http, resolver, Arc::new(Metrics::new()));
    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());

    let display = ui::LiveDisplay::start(recorder.subscribe(), Arc::clone(recorder.metrics()));
    let result = recorder.record(opts, cancel.clone()).await;
    display.finish().await;
    match result {
        Ok(report) => {
            ui::print_report(&report);
            let mut code = exit_code_for(&report);
            if let Some(upload) = &upload {
                // Ctrl+C is the normal way to end `record`; the upload still
                // runs, and a further Ctrl+C force-quits (it can be resumed).
                let upload_cancel = if cancel.is_cancelled() { CancellationToken::new() } else { cancel };
                if !upload.run_interactive(&report.dir, &upload_cancel).await && code == exit::OK {
                    code = exit::UPLOAD_FAILED;
                }
            }
            Ok(ExitCode::from(code))
        }
        Err(e) if is_offline(&e) => {
            eprintln!(" {}", friendly(e));
            Ok(ExitCode::from(exit::OFFLINE))
        }
        Err(Error::Cancelled) => Ok(ExitCode::from(exit::INTERRUPTED_BY_USER)),
        Err(e) => Err(friendly(e)),
    }
}

pub fn config_cmd(path: Option<PathBuf>, cmd: ConfigCommand) -> Result<ExitCode> {
    let path = path.or_else(Settings::default_path).context("no configuration directory on this system")?;
    match cmd {
        ConfigCommand::Path => {
            let state = if path.is_file() { "exists" } else { "not created yet; defaults apply" };
            println!("{} ({state})", path.display());
        }
        ConfigCommand::Show => {
            let settings = Settings::load(path.is_file().then_some(path.as_path()))?;
            print!("{}", toml::to_string_pretty(&settings).context("serializing configuration")?);
        }
        ConfigCommand::Init { force } => {
            if path.exists() && !force {
                bail!("{} already exists (use --force to overwrite)", path.display());
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            }
            let text = format!(
                "# KickCapture configuration. Command-line flags override these values.\n\n{}",
                toml::to_string_pretty(&Settings::default()).context("serializing configuration")?
            );
            std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
            println!("Wrote {}", path.display());
        }
    }
    Ok(ExitCode::from(exit::OK))
}

pub async fn qualities(settings: Settings, args: SourceArgs) -> Result<ExitCode> {
    let http = HttpClient::new(&settings.network)?;
    let resolver = resolver_for_input(&args.source, http)?;
    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());
    let resolved = match resolver.resolve(&cancel).await {
        Ok(r) => r,
        Err(e) if is_offline(&e) => {
            println!("Channel: {}\nStatus:  OFFLINE", resolver.channel());
            return Ok(ExitCode::from(exit::OFFLINE));
        }
        Err(e) => return Err(friendly(e)),
    };
    println!("Channel: {}", resolved.channel);
    println!("Status:  LIVE");
    if let Some(t) = &resolved.title {
        println!("Title:   {t}");
    }
    if let Some(c) = &resolved.category {
        println!("Category: {c}");
    }
    println!("\nAvailable qualities:\n");
    println!("{:<14} {:<12} {:>5} {:>12}", "NAME", "RESOLUTION", "FPS", "BITRATE");
    let n = resolved.available_qualities.len();
    for (i, q) in resolved.available_qualities.iter().enumerate() {
        let res = match (q.width, q.height) {
            (Some(w), Some(h)) => format!("{w}x{h}"),
            _ => "audio".into(),
        };
        let fps = q.frame_rate.map(|f| format!("{}", f.round() as u32)).unwrap_or_else(|| "-".into());
        let rate = q.bandwidth.map(|b| format!("{:.1} Mbps", b as f64 / 1e6)).unwrap_or_else(|| "-".into());
        let tag = if i == 0 {
            " (best)"
        } else if i + 1 == n || (i + 2 == n && !resolved.available_qualities[n - 1].has_video()) {
            if q.has_video() { " (worst)" } else { "" }
        } else {
            ""
        };
        println!("{:<14} {:<12} {:>5} {:>12}{tag}", q.name, res, fps, rate);
    }
    Ok(ExitCode::from(exit::OK))
}

async fn verify_cmd(path: PathBuf) -> Result<ExitCode> {
    let p = path.clone();
    let r = tokio::task::spawn_blocking(move || verify(&p)).await.context("verify task")??;
    println!("Recording:          {}", path.display());
    println!("Segments checked:   {}", r.segments_checked);
    println!("Bad segments:       {}", r.bad_segments.len());
    for (e, s, why) in r.bad_segments.iter().take(50) {
        println!("  {e}/{s}: {why}");
    }
    if !r.bad_inits.is_empty() {
        println!("Bad init sections:  {}", r.bad_inits.len());
        for (id, why) in &r.bad_inits {
            println!("  {id}: {why}");
        }
    }
    let ok = r.bad_segments.is_empty() && r.bad_inits.is_empty();
    println!("Result:             {}", if ok { "all segments intact" } else { "DAMAGED (run `kickcapture recover --no-resume` to rebuild)" });
    Ok(ExitCode::from(if ok { exit::OK } else { exit::INCOMPLETE }))
}

pub async fn inspect_cmd(args: InspectArgs) -> Result<ExitCode> {
    let path = args.path;
    if args.verify {
        if !path.is_dir() {
            bail!("--verify needs a recording directory, not a file");
        }
        return verify_cmd(path).await;
    }
    let p = path.clone();
    let report = tokio::task::spawn_blocking(move || inspect(&p)).await.context("inspect task")??;
    match report {
        InspectReport::Ts(r) => {
            println!("File:              {}", path.display());
            println!("Container:         MPEG-TS");
            println!("Size:              {}", format_bytes(r.size));
            println!("Packets:           {}", r.packets);
            if let Some(d) = r.duration_secs {
                println!("Duration (PCR):    {}", format_hms(secs_f64(d)));
            }
            println!("Sync losses:       {}", r.sync_losses);
            println!("PCR discontinuities: {}", r.pcr_discontinuities);
            println!("Continuity errors: {}", r.continuity_errors);
            println!("PIDs:");
            for (pid, count) in &r.pids {
                let mark = if Some(*pid) == r.pcr_pid { " (PCR)" } else { "" };
                println!("  0x{pid:04x}  {count:>10} packets{mark}");
            }
            let ok = r.sync_losses == 0 && r.packets > 0;
            println!("Structure:         {}", if ok { "valid" } else { "DAMAGED" });
            Ok(ExitCode::from(if ok { exit::OK } else { exit::INCOMPLETE }))
        }
        InspectReport::Mp4(r) => {
            println!("File:       {}", path.display());
            println!("Container:  ISO-BMFF / MP4");
            println!("Size:       {}", format_bytes(r.size));
            println!("Top-level boxes:");
            for (k, c) in &r.boxes {
                println!("  {k}  x{c}");
            }
            match &r.error {
                None => println!("Structure:  valid"),
                Some(e) => println!("Structure:  DAMAGED ({e})"),
            }
            Ok(ExitCode::from(if r.valid_structure { exit::OK } else { exit::INCOMPLETE }))
        }
        InspectReport::Recording { manifest: m, journal_lines_skipped } => {
            println!("Recording:     {}", path.display());
            println!("Channel:       {}", m.channel);
            if let Some(t) = &m.title {
                println!("Title:         {t}");
            }
            println!("Status:        {}", m.status);
            if let Some(r) = &m.end_reason {
                println!("End reason:    {r}");
            }
            if let Some(s) = m.started_at {
                println!("Started:       {s}");
            }
            if let Some(e) = m.ended_at {
                println!("Ended:         {e}");
            }
            if let Some(q) = &m.quality {
                println!("Quality:       {}", q.name);
            }
            if let Some(mt) = m.media_type {
                println!("Container:     {}", mt.label());
            }
            println!("Duration:      {}", format_hms(secs_f64(m.total_duration_seconds)));
            println!("Size:          {}", format_bytes(m.total_bytes));
            println!("Segments:      {}", m.segments.len());
            println!("Missing:       {}", m.missing_segments.len());
            for (e, a, b) in m.gap_ranges().iter().take(20) {
                println!("  gap: epoch {e}, sequences {a}-{b}");
            }
            println!("Sessions:      {}", m.sessions);
            for o in &m.outputs {
                println!("Output:        {} ({}, verified: {})", o.filename, format_bytes(o.size), o.verified);
            }
            if journal_lines_skipped > 0 {
                println!("Journal:       {journal_lines_skipped} damaged line(s) skipped");
            }
            let complete = m.status == RecordingStatus::Completed && m.missing_segments.is_empty();
            Ok(ExitCode::from(if complete { exit::OK } else { exit::INCOMPLETE }))
        }
    }
}

pub async fn recover(settings: Settings, args: RecoverArgs, show_banner: bool) -> Result<ExitCode> {
    let mut settings = settings;
    if args.delete_segments {
        settings.storage.preserve_segments = false;
    }
    if show_banner {
        ui::banner();
    }
    let dir = args.dir.clone();
    let verify = settings.storage.verify_checksums;
    let session: RecoveredSession = tokio::task::spawn_blocking(move || load_session(&dir, verify))
        .await
        .context("recovery task")??;
    let r = &session.report;
    eprintln!(" Recovery of {}", session.layout.root().display());
    eprintln!("   valid segments:       {}", r.segments_valid);
    eprintln!("   adopted segments:     {}", r.segments_adopted);
    eprintln!("   invalid segments:     {}", r.segments_invalid.len());
    for (e, s, why) in r.segments_invalid.iter().take(10) {
        eprintln!("     {e}/{s}: {why}");
    }
    eprintln!("   temp files removed:   {}", r.temp_files_removed);
    if r.journal_lines_skipped > 0 {
        eprintln!("   damaged journal lines skipped: {}", r.journal_lines_skipped);
    }

    let was_complete = session.manifest.status == RecordingStatus::Completed;
    let offline_reason = if was_complete {
        EndReason::StreamEnded
    } else if args.no_resume {
        EndReason::Fatal("recording was interrupted; finalized without resuming".into())
    } else {
        EndReason::Fatal("recording was interrupted and the stream is no longer available".into())
    };

    let resume_input = args.url.clone().or_else(|| {
        session.manifest.source.as_ref().and_then(|s| s.input.clone())
    });
    let can_resume = !args.no_resume && !was_complete && settings.storage.resume_interrupted_recordings;
    if can_resume && resume_input.is_none() {
        eprintln!(" This recording was made from a direct playlist URL, which is never stored; pass --url to resume it.");
    }
    if let (true, Some(input)) = (can_resume, resume_input) {
        let http = HttpClient::new(&settings.network)?;
        let resolver: Arc<dyn StreamResolver> = resolver_for_input(&input, http.clone())?;
        if resolver.channel() != session.manifest.channel && args.url.is_none() {
            bail!("recording channel mismatch");
        }
        let quality = args
            .quality
            .clone()
            .or_else(|| session.manifest.quality.as_ref().map(|q| q.name.clone()))
            .unwrap_or_else(|| settings.recording.default_quality.clone());
        let output_dir = session.layout.root().to_path_buf();
        let recorder = Recorder::new(settings.clone(), http, resolver, Arc::new(Metrics::new()));
        let cancel = CancellationToken::new();
        install_ctrl_c(cancel.clone());
        let opts =
            RecordOptions { quality, output_dir, max_duration: None, max_size: None, assemble: true, continue_after: None };
        let display = ui::LiveDisplay::start(recorder.subscribe(), Arc::clone(recorder.metrics()));
        let result = recorder.resume(session.clone(), opts, cancel).await;
        display.finish().await;
        match result {
            Ok(report) => {
                ui::print_report(&report);
                return Ok(exit_for(&report));
            }
            Err(e) if is_offline(&e) => eprintln!(" Stream is no longer live; finalizing captured footage."),
            Err(Error::Cancelled) => {}
            Err(e) => eprintln!(" Could not resume ({e}); finalizing captured footage."),
        }
    }

    let report = Recorder::finalize_offline(&settings, session, offline_reason).await?;
    ui::print_report(&report);
    Ok(exit_for(&report))
}
