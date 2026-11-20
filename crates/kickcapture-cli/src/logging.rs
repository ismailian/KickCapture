//! Structured logging. Console output is routed around the live progress
//! display so log lines never tear the in-place status block; detailed
//! diagnostics can additionally go to a file.

use std::{
    io::{self, IsTerminal, Write},
    path::Path,
    sync::Mutex,
};

use anyhow::Context;
use indicatif::MultiProgress;
use tracing_subscriber::{EnvFilter, Layer, fmt::MakeWriter, layer::SubscriberExt, util::SubscriberInitExt};

/// The progress display currently drawn on stderr, if any.
static ACTIVE: Mutex<Option<MultiProgress>> = Mutex::new(None);

pub fn set_active(display: Option<MultiProgress>) {
    *ACTIVE.lock().unwrap_or_else(|p| p.into_inner()) = display;
}

fn with_display_suspended(f: impl FnOnce()) {
    let active = ACTIVE.lock().unwrap_or_else(|p| p.into_inner()).clone();
    match active {
        Some(m) => m.suspend(f),
        None => f(),
    }
}

/// Prints a line above the progress display (or plainly when none).
pub fn print_line(line: &str) {
    with_display_suspended(|| eprintln!("{line}"));
}

/// Buffers one formatted event and emits it atomically on drop.
pub struct ConsoleWriter(Vec<u8>);

impl Write for ConsoleWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for ConsoleWriter {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let bytes = std::mem::take(&mut self.0);
        with_display_suspended(|| {
            let _ = io::stderr().lock().write_all(&bytes);
        });
    }
}

struct Console;

impl<'a> MakeWriter<'a> for Console {
    type Writer = ConsoleWriter;
    fn make_writer(&'a self) -> Self::Writer {
        ConsoleWriter(Vec::with_capacity(256))
    }
}

pub fn init(level: &str, verbose: u8, quiet: bool, log_file: Option<&Path>) -> anyhow::Result<()> {
    let level = match (quiet, verbose) {
        (true, _) => "warn",
        (_, 0) => level,
        (_, 1) => "debug",
        _ => "trace",
    };
    let console_filter = EnvFilter::try_from_env("KICKCAPTURE_LOG")
        .unwrap_or_else(|_| EnvFilter::new(format!("warn,kickcapture_core={level},kickcapture_youtube={level},kickcapture={level}")));
    let console = tracing_subscriber::fmt::layer()
        .with_writer(Console)
        .with_ansi(io::stderr().is_terminal())
        .without_time()
        .with_target(false)
        .compact()
        .with_filter(console_filter);

    let file_layer = match log_file {
        Some(path) => {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("opening log file {}", path.display()))?;
            Some(
                tracing_subscriber::fmt::layer()
                    .with_writer(Mutex::new(file))
                    .with_ansi(false)
                    .with_target(true)
                    .with_thread_ids(true)
                    .with_filter(EnvFilter::new("info,kickcapture_core=debug,kickcapture_youtube=debug,kickcapture=debug")),
            )
        }
        None => None,
    };

    tracing_subscriber::registry().with(console).with(file_layer).try_init().context("initializing logging")?;
    Ok(())
}
