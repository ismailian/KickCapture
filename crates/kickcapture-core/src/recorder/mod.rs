//! Recording lifecycle management.
//!
//! Concurrency model (actor style, no shared mutable state):
//!
//! ```text
//!  Poller task --(mpsc PollEvent)--> Coordinator (owns tracker, journal,
//!       ^                               manifest; single writer)
//!       |  Notify (re-resolve)            |  spawns, bounded by Semaphore
//!       +---------------------------------+--> download tasks (JoinSet)
//!                                               results via join_next()
//! ```

mod lifecycle;
mod manager;
mod poller;

use std::fmt;

pub use lifecycle::RecordingStatus;
pub use manager::{Continuation, MediaSegment, RecordOptions, Recorder, RecorderView, RecordingReport, SegmentTap};

/// Why capture stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndReason {
    UserStop,
    DurationLimit,
    SizeLimit,
    /// `#EXT-X-ENDLIST` was published.
    StreamEnded,
    /// The provider reports the stream offline.
    StreamOffline,
    /// Free space on the output volume fell below the configured minimum.
    LowDiskSpace,
    Fatal(String),
}

impl EndReason {
    pub fn is_clean(&self) -> bool {
        !matches!(self, Self::Fatal(_) | Self::LowDiskSpace)
    }
}

impl fmt::Display for EndReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UserStop => f.write_str("stopped by user"),
            Self::DurationLimit => f.write_str("duration limit reached"),
            Self::SizeLimit => f.write_str("size limit reached"),
            Self::StreamEnded => f.write_str("stream ended"),
            Self::StreamOffline => f.write_str("stream went offline"),
            Self::LowDiskSpace => f.write_str("stopped: low disk space"),
            Self::Fatal(e) => write!(f, "error: {e}"),
        }
    }
}
