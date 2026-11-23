//! Highlight detection and lossless clip cutting for KickCapture recordings.
//!
//! ```text
//! timeline  recording.ts <-> segments <-> stream time <-> wall clock (PDT)
//! ts        minimal MPEG-TS demuxer: the AAC (ADTS) audio track
//! audio     AAC decode (symphonia, pure Rust) -> loudness per 0.5 s
//! chat      chat.ndjson -> message rate and hype per 0.5 s
//! detect    relative loudness + chat spikes -> ranked moments
//! clips     moments -> segment-aligned byte ranges -> clips/NN/clip.ts
//! transcript  clip audio for speech-to-text; transcript.json, clip.srt,
//!             cuts moved out to sentence boundaries
//! stream    whole-stream transcription in chunks -> <recording>/transcript.json
//! ai        language-model moment finding: prompt, schema, answers, combining
//! review    your keep / discard decision and publishing texts (review.json)
//! ```
//!
//! Cuts are lossless: a clip is a run of whole segments copied out of
//! `recording.ts`. Kick segments start on a keyframe, so every clip plays
//! from its first frame, with no re-encoding.

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations, rust_2018_idioms)]

pub mod ai;
pub mod audio;
pub mod chat;
pub mod clips;
pub mod detect;
pub mod error;
pub mod timeline;
pub mod review;
pub mod stream;
pub mod transcript;
mod ts;

pub use clips::{CLIP_FILE, CLIP_INFO, CLIPS_DIR, ClipInfo, ClipOptions, MakeReport, make_clips};
pub use error::{Error, Result};

/// Analysis resolution: one value per half second.
pub const HOP_SECONDS: f64 = 0.5;
