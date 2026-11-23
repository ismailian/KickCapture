//! KickCapture's workflows, shared by the CLI and the desktop app.
//!
//! The engine crates (`kickcapture-core`, `-clips`, `-openai`, `-render`,
//! `-youtube`) do the work; this crate strings them together into the
//! steps a user starts, and reports progress through [`Reporter`] so any
//! front end can show it (progress bars in a terminal, panels in the app).
//!
//! ```text
//! watch       wait for a channel to go live, record every broadcast
//! recovery    repair / resume / finalize an interrupted recording
//! transcribe  whole-stream transcription in chunks
//! highlights  the language model's moments (transcript + chat + audio)
//! clipping    signals (+ moments) -> clips/
//! render      clips -> short.mp4 / wide.mp4 with FFmpeg
//! publish     what to upload for a clip, with which texts
//! ```

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations, rust_2018_idioms)]

pub mod clipping;
pub mod highlights;
pub mod publish;
pub mod recovery;
pub mod render;
pub mod transcribe;
pub mod watch;

use kickcapture_core::config::Settings;
use kickcapture_openai::OpenAiClient;

/// Where a workflow reports what it is doing. All methods have defaults, so
/// a front end implements only what it shows.
pub trait Reporter: Send + Sync {
    /// A line for the user ("3 of 12 chunks to send").
    fn info(&self, _msg: &str) {}
    /// Something went wrong but the work continues.
    fn warn(&self, msg: &str) {
        self.info(msg);
    }
    /// A determinate step: `done` of `total` (`unit` says what is counted).
    fn progress(&self, _stage: &str, _done: u64, _total: u64, _unit: &str) {}
    /// The current step finished (hide its progress bar).
    fn step_done(&self) {}
}

/// A reporter that shows nothing.
#[derive(Debug, Default, Clone, Copy)]
pub struct Silent;

impl Reporter for Silent {}

/// The OpenAI client from the configuration (key from `OPENAI_API_KEY`
/// or `openai.api_key`).
pub fn openai_client(settings: &Settings) -> anyhow::Result<OpenAiClient> {
    let key = settings.openai.api_key().ok_or(kickcapture_openai::Error::NoApiKey)?;
    Ok(OpenAiClient::new(key, &settings.openai.api_base, settings.network.connect_timeout())?)
}

/// Whether an error means the user stopped the work.
pub fn is_cancelled(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<kickcapture_openai::Error>(), Some(kickcapture_openai::Error::Cancelled))
        || matches!(e.downcast_ref::<kickcapture_render::Error>(), Some(kickcapture_render::Error::Cancelled))
        || matches!(e.downcast_ref::<kickcapture_core::Error>(), Some(kickcapture_core::Error::Cancelled))
        || matches!(e.downcast_ref::<kickcapture_youtube::Error>(), Some(kickcapture_youtube::Error::Cancelled))
}
