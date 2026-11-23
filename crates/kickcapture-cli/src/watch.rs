//! `kickcapture watch`: wait for channels to go live and record every
//! broadcast. Each channel runs its own independent loop (the pipeline's
//! [`WatchLoop`]); one channel's failure never stops the others.

use std::{
    process::ExitCode,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, bail};
use kickcapture_core::{
    config::Settings,
    http::HttpClient,
    recorder::{RecordingReport, RecordingStatus},
    resolver::{StreamResolver, resolver_for_input},
    util::{format_bytes, format_hms, parse_duration, secs_f64},
};
use kickcapture_pipeline::watch::{MIN_INTERVAL, WatchLoop, WatchObserver, WatchPhase};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::{
    args::WatchArgs,
    commands::{apply_flags, exit, install_ctrl_c},
    ui::{self, ChannelPhase, ChannelState},
};

/// Shows a watch loop's phases in the terminal display.
struct TerminalObserver(Arc<Mutex<ChannelState>>);

impl WatchObserver for TerminalObserver {
    fn phase(&self, phase: WatchPhase) {
        let p = match phase {
            WatchPhase::Checking => ChannelPhase::Checking,
            WatchPhase::Waiting { next_check, note } => ChannelPhase::Waiting { next_check, note },
            WatchPhase::Recording(live) => ChannelPhase::Recording { view: live.view, metrics: live.metrics },
            WatchPhase::Stopped(why) => ChannelPhase::Stopped(why),
        };
        self.0.lock().unwrap_or_else(|e| e.into_inner()).phase = p;
    }

    fn recorded(&self, _report: &RecordingReport) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).recordings += 1;
    }
}

pub async fn watch(settings: Settings, args: WatchArgs, show_banner: bool) -> Result<ExitCode> {
    let mut settings = settings;
    let opts = apply_flags(&mut settings, &args.flags)?;
    let interval = parse_duration(&args.interval)?;
    if interval < MIN_INTERVAL {
        bail!("--interval must be at least {}s", MIN_INTERVAL.as_secs());
    }
    let http = HttpClient::new(&settings.network)?;
    let mut resolvers: Vec<Arc<dyn StreamResolver>> = Vec::new();
    for input in &args.channels {
        let r = resolver_for_input(input, http.clone())?;
        if r.persistable_input().is_none() {
            bail!("`watch` takes Kick channels; use `record` for a direct playlist URL ({input})");
        }
        if !resolvers.iter().any(|x| x.channel() == r.channel()) {
            resolvers.push(r);
        }
    }
    if show_banner {
        ui::banner();
    }

    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());
    let settings = Arc::new(settings);
    let states: Vec<(String, Arc<Mutex<ChannelState>>)> =
        resolvers.iter().map(|r| (r.channel().to_owned(), ChannelState::new())).collect();
    let display = ui::WatchDisplay::start(states.clone());

    let mut tasks = JoinSet::new();
    for (i, (resolver, (_, state))) in resolvers.into_iter().zip(&states).enumerate() {
        let w = WatchLoop {
            settings: Arc::clone(&settings),
            http: http.clone(),
            resolver,
            opts: opts.clone(),
            interval,
            cancel: cancel.clone(),
            // Spread the first checks so channels are not polled in a burst.
            initial_delay: Duration::from_millis(750 * i as u64),
            observer: Arc::new(TerminalObserver(Arc::clone(state))),
        };
        tasks.spawn(w.run());
    }
    let mut reports: Vec<RecordingReport> = Vec::new();
    while let Some(res) = tasks.join_next().await {
        match res {
            Ok(mut r) => reports.append(&mut r),
            Err(e) => tracing::error!("channel task failed: {e}"),
        }
    }
    display.finish().await;

    if reports.is_empty() {
        eprintln!("\n No recordings were made.");
        return Ok(ExitCode::from(exit::OK));
    }
    eprintln!("\n Recordings this session:");
    for r in &reports {
        eprintln!(
            "   {:<11} {}  {}  {} missing  {}",
            r.status.label(),
            format_hms(secs_f64(r.duration_secs)),
            format_bytes(r.bytes),
            r.missing,
            r.dir.display()
        );
    }
    let all_complete = reports.iter().all(|r| r.status == RecordingStatus::Completed);
    Ok(ExitCode::from(if all_complete { exit::OK } else { exit::INCOMPLETE }))
}
