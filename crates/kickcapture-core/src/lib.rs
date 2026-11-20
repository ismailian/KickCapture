//! KickCapture core: a livestream acquisition engine.
//!
//! The crate is layered so that provider specific code (Kick) never leaks into
//! the generic HLS engine:
//!
//! ```text
//! resolver (trait) -- kick / direct --> stream (qualities) --> hls (parser)
//!                                                     |
//!          recorder (coordinator actor) <-------------+
//!            +- downloader (bounded, retrying, streaming-to-disk workers)
//!            +- segments   (sequence tracking, dedup, prefetch, gaps)
//!            +- storage    (layout, append-only journal, atomic manifest)
//!            +- monitor    (lock-free metrics)
//! assembler (ts / fmp4) - recovery (journal replay) - inspect (container scan)
//! ```

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations, rust_2018_idioms)]

pub mod assembler;
pub mod config;
pub mod downloader;
pub mod error;
pub mod hls;
pub mod http;
pub mod inspect;
pub mod kick;
pub mod monitor;
pub mod recorder;
pub mod recovery;
pub mod resolver;
pub mod segments;
pub mod storage;
pub mod stream;
pub mod util;

pub use error::{Error, Result};

/// Version of the engine, embedded into manifests.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
