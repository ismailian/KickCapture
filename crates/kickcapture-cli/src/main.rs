//! `kickcapture` - native Kick livestream recorder.

#![forbid(unsafe_code)]

mod args;
mod clips;
mod commands;
mod logging;
mod progress;
mod render;
mod review;
mod transcribe;
mod ui;
mod watch;
mod youtube;

use std::process::ExitCode;

use clap::Parser;
use kickcapture_core::config::Settings;

use crate::args::{Cli, Command};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let settings = match Settings::load(cli.config.as_deref()) {
        Ok(s) => s,
        // `config` must keep working (e.g. `init --force`) when the file is broken.
        Err(_) if matches!(cli.command, Command::Config(_)) => Settings::default(),
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(commands::exit::ERROR);
        }
    };
    if let Err(e) = logging::init(&settings.general.log_level, cli.verbose, cli.quiet, cli.log_file.as_deref()) {
        eprintln!("error: {e:#}");
        return ExitCode::from(commands::exit::ERROR);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().thread_name("kickcapture").build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start async runtime: {e}");
            return ExitCode::from(commands::exit::ERROR);
        }
    };
    let banner = !cli.no_banner && !cli.quiet;
    let config_path = cli.config.clone();
    let result = runtime.block_on(async move {
        match cli.command {
            Command::Record(args) => commands::record(settings, args, banner).await,
            Command::Qualities(args) => commands::qualities(settings, args).await,
            Command::Watch(args) => watch::watch(settings, args, banner).await,
            Command::Inspect(args) => commands::inspect_cmd(args).await,
            Command::Recover(args) => commands::recover(settings, args, banner).await,
            Command::Clips(args) => clips::clips_cmd(settings, args).await,
            Command::Transcribe(args) => transcribe::transcribe_cmd(settings, args).await,
            Command::Review(args) => review::review_cmd(settings, args).await,
            Command::Render(args) => render::render_cmd(settings, args).await,
            Command::Publish(args) => youtube::publish_cmd(settings, config_path, args).await,
            Command::Youtube(cmd) => youtube::youtube_cmd(settings, config_path, cmd).await,
            Command::Config(cmd) => commands::config_cmd(config_path, cmd),
        }
    });
    // Do not wait for lingering background tasks (e.g. the Ctrl+C listener).
    runtime.shutdown_timeout(std::time::Duration::from_millis(200));
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(commands::exit::ERROR)
        }
    }
}
