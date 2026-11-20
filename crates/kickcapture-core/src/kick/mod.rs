//! Kick provider: channel normalization and playback resolution.
//!
//! Behaviour modelled after Streamlink's Kick plugin (BSD-2-Clause,
//! <https://github.com/streamlink/streamlink>); implemented independently.

pub mod chat;
mod channel;
mod resolver;

pub use channel::normalize_channel;
pub use resolver::{KICK_API_BASE, KickResolver};
