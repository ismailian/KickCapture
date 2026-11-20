//! Lock-free recording metrics. Workers update relaxed atomics; the UI takes
//! a [`MetricsSnapshot`] once per second and derives rates from deltas.

use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub struct Metrics {
    started: Instant,
    /// Raw bytes received from the network (including failed attempts).
    pub network_bytes: AtomicU64,
    /// Bytes of verified, committed segments.
    pub recorded_bytes: AtomicU64,
    /// Committed media duration in milliseconds.
    pub recorded_ms: AtomicU64,
    pub segments_downloaded: AtomicU64,
    pub segments_failed: AtomicU64,
    pub segments_missing: AtomicU64,
    pub retries: AtomicU64,
    pub playlist_reloads: AtomicU64,
    pub current_sequence: AtomicU64,
    pub disk_write_failures: AtomicU64,
    /// Unix millis of the last committed segment (0 = never).
    pub last_segment_unix_ms: AtomicU64,
    pub assembly_ms: AtomicU64,
    /// Chat messages captured (`chat.ndjson`).
    pub chat_messages: AtomicU64,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MetricsSnapshot {
    pub elapsed_ms: u64,
    pub network_bytes: u64,
    pub recorded_bytes: u64,
    pub recorded_ms: u64,
    pub segments_downloaded: u64,
    pub segments_failed: u64,
    pub segments_missing: u64,
    pub retries: u64,
    pub playlist_reloads: u64,
    pub current_sequence: u64,
    pub disk_write_failures: u64,
    pub last_segment_unix_ms: u64,
    pub assembly_ms: u64,
    pub chat_messages: u64,
}

pub(crate) fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            network_bytes: AtomicU64::new(0),
            recorded_bytes: AtomicU64::new(0),
            recorded_ms: AtomicU64::new(0),
            segments_downloaded: AtomicU64::new(0),
            segments_failed: AtomicU64::new(0),
            segments_missing: AtomicU64::new(0),
            retries: AtomicU64::new(0),
            playlist_reloads: AtomicU64::new(0),
            current_sequence: AtomicU64::new(0),
            disk_write_failures: AtomicU64::new(0),
            last_segment_unix_ms: AtomicU64::new(0),
            assembly_ms: AtomicU64::new(0),
            chat_messages: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn add(counter: &AtomicU64, v: u64) {
        counter.fetch_add(v, Relaxed);
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            elapsed_ms: self.started.elapsed().as_millis() as u64,
            network_bytes: self.network_bytes.load(Relaxed),
            recorded_bytes: self.recorded_bytes.load(Relaxed),
            recorded_ms: self.recorded_ms.load(Relaxed),
            segments_downloaded: self.segments_downloaded.load(Relaxed),
            segments_failed: self.segments_failed.load(Relaxed),
            segments_missing: self.segments_missing.load(Relaxed),
            retries: self.retries.load(Relaxed),
            playlist_reloads: self.playlist_reloads.load(Relaxed),
            current_sequence: self.current_sequence.load(Relaxed),
            disk_write_failures: self.disk_write_failures.load(Relaxed),
            last_segment_unix_ms: self.last_segment_unix_ms.load(Relaxed),
            assembly_ms: self.assembly_ms.load(Relaxed),
            chat_messages: self.chat_messages.load(Relaxed),
        }
    }

    /// Seconds since the last committed segment, if any.
    pub fn since_last_segment_secs(snapshot: &MetricsSnapshot) -> Option<u64> {
        (snapshot.last_segment_unix_ms != 0)
            .then(|| unix_ms().saturating_sub(snapshot.last_segment_unix_ms) / 1000)
    }
}
