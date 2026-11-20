//! Segment tracking: deduplication, sequence gap detection, Kick prefetch
//! reconciliation and failure / recovery-window bookkeeping.
//!
//! The tracker is a pure state machine (no I/O, no clocks of its own): the
//! recorder feeds it playlists and download outcomes and executes the
//! [`Action`]s it returns. That keeps the policy fully unit-testable.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    time::{Duration, Instant},
};

use url::Url;

use crate::{
    downloader::DownloadedFile,
    hls::{ByteRange, InitSection, MediaPlaylist},
};

pub type SegmentKey = (u32, u64);

/// Lifecycle of a single media segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentState {
    /// Listed in the playlist, not yet requested.
    Available,
    /// Announced via `EXT-X-PREFETCH`; not a completed segment yet.
    Prefetched,
    Downloading,
    /// Payload on disk, waiting to be journaled.
    Downloaded,
    /// Journaled with checksum: safely recorded.
    Verified,
    Failed,
    Missing,
}

/// Everything needed to fetch and later describe one segment.
#[derive(Debug, Clone)]
pub struct SegmentJob {
    pub epoch: u32,
    pub sequence: u64,
    pub uri: Url,
    pub byte_range: Option<ByteRange>,
    pub duration: f64,
    pub discontinuity: bool,
    pub init: Option<InitSection>,
    pub program_date_time: Option<String>,
}

impl SegmentJob {
    pub fn key(&self) -> SegmentKey {
        (self.epoch, self.sequence)
    }
}

/// Instructions for the recorder.
#[derive(Debug)]
pub enum Action {
    Download(SegmentJob),
    DownloadInit(InitSection),
    /// Low-latency: fetch an announced-but-unpublished segment early.
    DownloadPrefetch(Url),
    /// A prefetched payload was confirmed as this segment: commit it
    /// without downloading again.
    AdoptPrefetch { job: SegmentJob, file: DownloadedFile },
    /// Prefetched payload that never became a segment.
    DiscardFile(PathBuf),
    Missing { epoch: u32, sequence: u64, reason: String },
    NewEpoch { epoch: u32, reason: String },
}

#[derive(Debug)]
struct Entry {
    state: SegmentState,
    job: SegmentJob,
    failures: u32,
    first_failure: Option<Instant>,
}

#[derive(Debug)]
enum PrefetchState {
    Hinted,
    InFlight,
    Ready(DownloadedFile),
    Failed,
}

#[derive(Debug)]
struct PrefetchEntry {
    state: PrefetchState,
    last_seen: Instant,
    /// Segment that turned out to be this prefetch while it was in flight.
    waiting: Option<SegmentKey>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InitState {
    InFlight,
    Ready,
    Failed,
}

#[derive(Debug)]
pub struct SegmentTracker {
    epoch: u32,
    low_latency: bool,
    recovery_window: Duration,
    entries: BTreeMap<SegmentKey, Entry>,
    /// Final keys (verified or missing): never touched again.
    done: HashSet<SegmentKey>,
    highest_seen: Option<u64>,
    window_start: Option<u64>,
    prefetch: HashMap<String, PrefetchEntry>,
    inits: HashMap<String, InitState>,
    stop_scheduling: bool,
    scheduled_secs: f64,
    /// Media seconds to capture before scheduling stops (duration limit).
    budget_secs: Option<f64>,
    /// Pending start offset from the live edge (applied to the first playlist).
    live_edge: Option<u32>,
    /// Segments below this sequence (in that epoch) are skipped, not missing.
    floor: Option<SegmentKey>,
}

/// Prefetch identity: host + path (query tokens may rotate).
fn uri_key(u: &Url) -> String {
    format!("{}{}", u.host_str().unwrap_or_default(), u.path())
}

const PREFETCH_TTL: Duration = Duration::from_secs(60);
/// Larger forward jumps are treated as a stream restart, not a gap.
const MAX_GAP: u64 = 10_000;

impl SegmentTracker {
    pub fn new(epoch: u32, low_latency: bool, recovery_window: Duration) -> Self {
        Self {
            epoch,
            low_latency,
            recovery_window,
            entries: BTreeMap::new(),
            done: HashSet::new(),
            highest_seen: None,
            window_start: None,
            prefetch: HashMap::new(),
            inits: HashMap::new(),
            stop_scheduling: false,
            scheduled_secs: 0.0,
            budget_secs: None,
            live_edge: None,
            floor: None,
        }
    }

    /// Seeds state from a previous session (recovery): already-recorded
    /// keys are never downloaded again.
    pub fn seed(&mut self, done: impl IntoIterator<Item = SegmentKey>, highest_seen: Option<u64>, inits: impl IntoIterator<Item = String>) {
        self.done.extend(done);
        self.highest_seen = highest_seen;
        for id in inits {
            self.inits.insert(id, InitState::Ready);
        }
    }

    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Starts a new epoch (new broadcast / sequence reset).
    pub fn new_epoch(&mut self, reason: &str, out: &mut Vec<Action>) {
        // Anything of the old epoch that is not in flight can no longer be fetched.
        let old: Vec<SegmentKey> = self
            .entries
            .iter()
            .filter(|(_, e)| e.state != SegmentState::Downloading)
            .map(|(k, _)| *k)
            .collect();
        for k in old {
            self.entries.remove(&k);
            self.done.insert(k);
            out.push(Action::Missing { epoch: k.0, sequence: k.1, reason: "stream restarted before retrieval".into() });
        }
        self.epoch += 1;
        self.highest_seen = None;
        self.window_start = None;
        out.push(Action::NewEpoch { epoch: self.epoch, reason: reason.to_owned() });
    }

    /// Stop creating new downloads (duration limit reached / stopping).
    pub fn stop_scheduling(&mut self) {
        self.stop_scheduling = true;
    }

    /// Start `n` segments behind the live edge instead of capturing the
    /// whole backlog. Only affects a fresh recording's first playlist.
    pub fn set_live_edge(&mut self, n: u32) {
        self.live_edge = Some(n.max(1));
    }

    /// Continue exactly after `sequence` of the same stream (a previous
    /// recording's last segment). Older segments are skipped; anything
    /// between `sequence` and the first available one is reported missing.
    pub fn continue_after(&mut self, sequence: u64) {
        self.live_edge = None;
        self.floor = Some((self.epoch, sequence + 1));
        self.highest_seen = Some(sequence);
    }

    /// Smallest key that is not final yet (in flight, failed awaiting a
    /// retry, ...). Everything below it is settled: verified or missing.
    pub fn lowest_pending(&self) -> Option<SegmentKey> {
        self.entries.keys().next().copied()
    }

    /// Limits the total media duration handed out for download.
    pub fn set_duration_budget(&mut self, secs: f64) {
        self.budget_secs = Some(secs);
    }

    pub fn is_scheduling_stopped(&self) -> bool {
        self.stop_scheduling
    }

    /// Media seconds handed out for download so far.
    pub fn scheduled_secs(&self) -> f64 {
        self.scheduled_secs
    }

    /// Segments not yet final (in flight, failed awaiting retry, ...).
    pub fn pending(&self) -> usize {
        self.entries.len()
    }

    fn missing(&mut self, key: SegmentKey, reason: impl Into<String>, out: &mut Vec<Action>) {
        self.entries.remove(&key);
        if self.done.insert(key) {
            out.push(Action::Missing { epoch: key.0, sequence: key.1, reason: reason.into() });
        }
    }

    /// Processes a freshly fetched media playlist.
    pub fn ingest(&mut self, pl: &MediaPlaylist, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(last) = pl.last_sequence() else {
            self.ingest_prefetch(pl, now, &mut out);
            return out;
        };
        let first = pl.media_sequence;
        if let Some(n) = self.live_edge.take()
            && self.highest_seen.is_none()
            && self.done.is_empty()
            && self.floor.is_none()
        {
            let start = (last + 1).saturating_sub(u64::from(n)).max(first);
            self.floor = Some((self.epoch, start));
        }

        // Sequence reset: the whole new window lies before the previous one.
        if let Some(ws) = self.window_start
            && last + 1 < ws
        {
            self.new_epoch("media sequence reset", &mut out);
        }
        // Forward jump: segments that rolled off before we ever saw them.
        if let Some(h) = self.highest_seen
            && first > h + 1
        {
            if first - h > MAX_GAP {
                self.new_epoch("media sequence jump", &mut out);
            } else {
                let epoch = self.epoch;
                for seq in h + 1..first {
                    self.missing((epoch, seq), "expired from playlist before it could be retrieved", &mut out);
                }
            }
        }
        // Rolled off before a successful download.
        let epoch = self.epoch;
        let expired: Vec<SegmentKey> = self
            .entries
            .range((epoch, 0)..(epoch, first))
            .filter(|(_, e)| matches!(e.state, SegmentState::Available | SegmentState::Failed))
            .map(|(k, _)| *k)
            .collect();
        for k in expired {
            self.missing(k, "expired from playlist before retrieval succeeded", &mut out);
        }

        for seg in &pl.segments {
            let key = (epoch, seg.sequence);
            if self.done.contains(&key) || self.floor.is_some_and(|(e, f)| e == epoch && seg.sequence < f) {
                continue;
            }
            if seg.gap {
                self.missing(key, "source marked segment as unavailable (EXT-X-GAP)", &mut out);
                continue;
            }
            if let Some(init) = &seg.init {
                let id = init.id();
                let retry = match self.inits.get(&id) {
                    None | Some(InitState::Failed) => true,
                    Some(_) => false,
                };
                if retry && !self.stop_scheduling {
                    self.inits.insert(id, InitState::InFlight);
                    out.push(Action::DownloadInit(init.clone()));
                }
            }
            if let Some(e) = self.entries.get_mut(&key) {
                // Refresh URI (tokens may rotate) and retry failures in window.
                e.job.uri = seg.uri.clone();
                if e.state == SegmentState::Failed && !self.stop_scheduling {
                    let within = e.first_failure.is_none_or(|t| now.duration_since(t) <= self.recovery_window);
                    if within {
                        e.state = SegmentState::Downloading;
                        out.push(Action::Download(e.job.clone()));
                    } else {
                        let n = e.failures;
                        self.missing(key, format!("download failed {n} times within the recovery window"), &mut out);
                    }
                }
                continue;
            }
            if let Some(b) = self.budget_secs
                && self.scheduled_secs >= b - 1e-6
            {
                self.stop_scheduling = true;
            }
            if self.stop_scheduling {
                continue;
            }
            let job = SegmentJob {
                epoch,
                sequence: seg.sequence,
                uri: seg.uri.clone(),
                byte_range: seg.byte_range,
                duration: seg.duration,
                discontinuity: seg.discontinuity,
                init: seg.init.clone(),
                program_date_time: seg.program_date_time.clone(),
            };
            self.scheduled_secs += job.duration;
            let pkey = uri_key(&seg.uri);
            let state = match self.prefetch.get_mut(&pkey) {
                Some(p) => match std::mem::replace(&mut p.state, PrefetchState::Hinted) {
                    PrefetchState::Ready(file) => {
                        self.prefetch.remove(&pkey);
                        out.push(Action::AdoptPrefetch { job: job.clone(), file });
                        SegmentState::Downloaded
                    }
                    PrefetchState::InFlight => {
                        p.state = PrefetchState::InFlight;
                        p.waiting = Some(key);
                        SegmentState::Downloading
                    }
                    PrefetchState::Hinted | PrefetchState::Failed => {
                        self.prefetch.remove(&pkey);
                        out.push(Action::Download(job.clone()));
                        SegmentState::Downloading
                    }
                },
                None => {
                    out.push(Action::Download(job.clone()));
                    SegmentState::Downloading
                }
            };
            self.entries.insert(key, Entry { state, job, failures: 0, first_failure: None });
        }
        self.highest_seen = Some(self.highest_seen.map_or(last, |h| h.max(last)));
        self.window_start = Some(first);
        self.ingest_prefetch(pl, now, &mut out);
        out
    }

    fn ingest_prefetch(&mut self, pl: &MediaPlaylist, now: Instant, out: &mut Vec<Action>) {
        for hint in &pl.prefetch {
            let key = uri_key(&hint.uri);
            if let Some(p) = self.prefetch.get_mut(&key) {
                p.last_seen = now;
                continue;
            }
            if self.stop_scheduling {
                continue;
            }
            let state = if self.low_latency {
                out.push(Action::DownloadPrefetch(hint.uri.clone()));
                PrefetchState::InFlight
            } else {
                PrefetchState::Hinted
            };
            self.prefetch.insert(key, PrefetchEntry { state, last_seen: now, waiting: None });
        }
        // Forget hints that never materialized.
        let stale: Vec<String> = self
            .prefetch
            .iter()
            .filter(|(_, p)| {
                p.waiting.is_none()
                    && !matches!(p.state, PrefetchState::InFlight)
                    && now.duration_since(p.last_seen) > PREFETCH_TTL
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in stale {
            if let Some(PrefetchEntry { state: PrefetchState::Ready(f), .. }) = self.prefetch.remove(&k) {
                out.push(Action::DiscardFile(f.path));
            }
        }
    }

    /// Number of prefetch hints currently tracked (diagnostics).
    pub fn prefetch_count(&self) -> usize {
        self.prefetch.len()
    }

    /// State of a segment, if tracked.
    pub fn state(&self, key: SegmentKey) -> Option<SegmentState> {
        if let Some(e) = self.entries.get(&key) {
            return Some(e.state);
        }
        self.done.contains(&key).then_some(SegmentState::Verified)
    }

    /// A segment was journaled.
    pub fn mark_verified(&mut self, key: SegmentKey) {
        self.entries.remove(&key);
        self.done.insert(key);
    }

    pub fn mark_failed(&mut self, key: SegmentKey, now: Instant) {
        if let Some(e) = self.entries.get_mut(&key) {
            e.state = SegmentState::Failed;
            e.failures += 1;
            e.first_failure.get_or_insert(now);
        }
    }

    /// Permanently give up on a segment.
    pub fn mark_missing(&mut self, key: SegmentKey, reason: impl Into<String>) -> Vec<Action> {
        let mut out = Vec::new();
        self.missing(key, reason, &mut out);
        out
    }

    pub fn init_done(&mut self, id: String, ok: bool) {
        self.inits.insert(id, if ok { InitState::Ready } else { InitState::Failed });
    }

    /// Outcome of a prefetch download.
    pub fn prefetch_done(&mut self, uri: &Url, result: Option<DownloadedFile>) -> Vec<Action> {
        let mut out = Vec::new();
        let key = uri_key(uri);
        let Some(p) = self.prefetch.get_mut(&key) else {
            if let Some(f) = result {
                out.push(Action::DiscardFile(f.path));
            }
            return out;
        };
        match (p.waiting.take(), result) {
            (Some(seg), Some(file)) => {
                self.prefetch.remove(&key);
                if let Some(e) = self.entries.get_mut(&seg) {
                    e.state = SegmentState::Downloaded;
                    out.push(Action::AdoptPrefetch { job: e.job.clone(), file });
                } else {
                    out.push(Action::DiscardFile(file.path));
                }
            }
            (Some(seg), None) => {
                self.prefetch.remove(&key);
                if let Some(e) = self.entries.get_mut(&seg) {
                    if self.stop_scheduling {
                        e.state = SegmentState::Failed;
                    } else {
                        out.push(Action::Download(e.job.clone()));
                    }
                }
            }
            (None, Some(file)) => p.state = PrefetchState::Ready(file),
            (None, None) => p.state = PrefetchState::Failed,
        }
        out
    }

    /// Ends tracking. Unfinished segments *before* the last recorded one are
    /// gaps; those after it are simply beyond the stop point.
    pub fn finish(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        let last_done: HashMap<u32, u64> = self.done.iter().fold(HashMap::new(), |mut m, (e, s)| {
            let v = m.entry(*e).or_insert(*s);
            *v = (*v).max(*s);
            m
        });
        let keys: Vec<SegmentKey> = self.entries.keys().copied().collect();
        for key in keys {
            if last_done.get(&key.0).is_some_and(|&l| key.1 < l) {
                self.missing(key, "not retrieved before the recording stopped", &mut out);
            } else {
                self.entries.remove(&key);
            }
        }
        for (_, p) in self.prefetch.drain() {
            if let PrefetchState::Ready(f) = p.state {
                out.push(Action::DiscardFile(f.path));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hls::parse_media_playlist;

    fn base() -> Url {
        Url::parse("https://cdn.example.com/live/playlist.m3u8").unwrap()
    }

    fn playlist(first: u64, count: u64, prefetch: &[u64]) -> MediaPlaylist {
        let mut s = format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:{first}\n");
        for i in first..first + count {
            s.push_str(&format!("#EXTINF:2.0,\nseg{i}.ts\n"));
        }
        for p in prefetch {
            s.push_str(&format!("#EXT-X-PREFETCH:seg{p}.ts\n"));
        }
        parse_media_playlist(&s, &base()).unwrap()
    }

    fn downloads(actions: &[Action]) -> Vec<u64> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Download(j) => Some(j.sequence),
                _ => None,
            })
            .collect()
    }

    fn missing(actions: &[Action]) -> Vec<u64> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Missing { sequence, .. } => Some(*sequence),
                _ => None,
            })
            .collect()
    }

    fn file(name: &str) -> DownloadedFile {
        DownloadedFile { path: PathBuf::from(name), size: 1, checksum: "c".into() }
    }

    #[test]
    fn no_duplicate_downloads_across_refreshes() {
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        let now = Instant::now();
        assert_eq!(downloads(&t.ingest(&playlist(10, 3, &[]), now)), [10, 11, 12]);
        // Same window again while in flight: nothing new.
        assert!(downloads(&t.ingest(&playlist(10, 3, &[]), now)).is_empty());
        for s in 10..=12 {
            t.mark_verified((0, s));
        }
        assert_eq!(downloads(&t.ingest(&playlist(11, 3, &[]), now)), [13]);
        assert_eq!(t.state((0, 11)), Some(SegmentState::Verified));
    }

    #[test]
    fn detects_sequence_gap() {
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        let now = Instant::now();
        t.ingest(&playlist(1000, 4, &[]), now);
        for s in 1000..=1003 {
            t.mark_verified((0, s));
        }
        // 1004 rolled off while we were offline.
        let a = t.ingest(&playlist(1005, 2, &[]), now);
        assert_eq!(missing(&a), [1004]);
        assert_eq!(downloads(&a), [1005, 1006]);
    }

    #[test]
    fn failed_segments_retry_within_window_then_go_missing() {
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(10));
        let t0 = Instant::now();
        t.ingest(&playlist(1, 2, &[]), t0);
        t.mark_verified((0, 2));
        t.mark_failed((0, 1), t0);
        assert_eq!(downloads(&t.ingest(&playlist(1, 2, &[]), t0 + Duration::from_secs(5))), [1]);
        t.mark_failed((0, 1), t0 + Duration::from_secs(6));
        let a = t.ingest(&playlist(1, 2, &[]), t0 + Duration::from_secs(11));
        assert_eq!(missing(&a), [1]);
        // And when it rolls off while failed:
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        t.ingest(&playlist(1, 2, &[]), t0);
        t.mark_failed((0, 1), t0);
        t.mark_verified((0, 2));
        assert_eq!(missing(&t.ingest(&playlist(2, 2, &[]), t0)), [1]);
    }

    #[test]
    fn prefetch_is_tracked_not_downloaded_by_default() {
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        let now = Instant::now();
        let a = t.ingest(&playlist(500, 3, &[503, 504]), now);
        assert_eq!(downloads(&a), [500, 501, 502]);
        assert!(!a.iter().any(|a| matches!(a, Action::DownloadPrefetch(_))));
        assert_eq!(t.prefetch_count(), 2);
        // 503 becomes a real segment: downloaded once, prefetch reconciled.
        let a = t.ingest(&playlist(501, 3, &[504, 505]), now);
        assert_eq!(downloads(&a), [503]);
        assert_eq!(t.prefetch_count(), 2);
    }

    #[test]
    fn low_latency_prefetch_is_adopted_without_redownload() {
        let mut t = SegmentTracker::new(0, true, Duration::from_secs(60));
        let now = Instant::now();
        let a = t.ingest(&playlist(500, 1, &[501, 502]), now);
        assert_eq!(a.iter().filter(|a| matches!(a, Action::DownloadPrefetch(_))).count(), 2);
        let u501 = base().join("seg501.ts").unwrap();
        let u502 = base().join("seg502.ts").unwrap();
        // 501 finishes before it is published.
        assert!(t.prefetch_done(&u501, Some(file("p501"))).is_empty());
        // 502 is published while still in flight.
        let a = t.ingest(&playlist(500, 3, &[]), now);
        assert!(downloads(&a).is_empty(), "{a:?}");
        assert!(matches!(&a[..], [Action::AdoptPrefetch { job, .. }] if job.sequence == 501));
        let a = t.prefetch_done(&u502, Some(file("p502")));
        assert!(matches!(&a[..], [Action::AdoptPrefetch { job, .. }] if job.sequence == 502));
    }

    #[test]
    fn low_latency_failed_prefetch_falls_back_to_download() {
        let mut t = SegmentTracker::new(0, true, Duration::from_secs(60));
        let now = Instant::now();
        t.ingest(&playlist(1, 1, &[2]), now);
        t.ingest(&playlist(1, 2, &[]), now);
        let a = t.prefetch_done(&base().join("seg2.ts").unwrap(), None);
        assert_eq!(downloads(&a), [2]);
    }

    #[test]
    fn sequence_reset_starts_new_epoch() {
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        let now = Instant::now();
        t.ingest(&playlist(5000, 3, &[]), now);
        for s in 5000..=5002 {
            t.mark_verified((0, s));
        }
        let a = t.ingest(&playlist(0, 2, &[]), now);
        assert!(a.iter().any(|a| matches!(a, Action::NewEpoch { epoch: 1, .. })));
        assert_eq!(t.epoch(), 1);
        assert!(a.iter().any(|a| matches!(a, Action::Download(j) if j.key() == (1, 0))));
    }

    #[test]
    fn finish_reports_interior_gaps_only() {
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        let now = Instant::now();
        t.ingest(&playlist(1, 4, &[]), now);
        t.mark_verified((0, 1));
        t.mark_failed((0, 2), now);
        t.mark_verified((0, 3));
        // 4 still in flight beyond the last recorded segment.
        assert_eq!(missing(&t.finish()), [2]);
        assert_eq!(t.pending(), 0);
    }

    #[test]
    fn seeded_segments_are_not_downloaded_again() {
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        t.seed([(0, 1), (0, 2)], Some(2), []);
        assert_eq!(downloads(&t.ingest(&playlist(1, 4, &[]), Instant::now())), [3, 4]);
    }

    #[test]
    fn live_edge_skips_backlog_without_gaps() {
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        t.set_live_edge(3);
        let now = Instant::now();
        let a = t.ingest(&playlist(100, 15, &[]), now);
        assert_eq!(downloads(&a), [112, 113, 114]);
        assert!(missing(&a).is_empty());
        // The skipped backlog never comes back, and nothing is reported missing.
        let a = t.ingest(&playlist(101, 15, &[]), now);
        assert_eq!(downloads(&a), [115]);
        assert!(missing(&a).is_empty());
        for s in 112..=115 {
            t.mark_verified((0, s));
        }
        assert!(missing(&t.finish()).is_empty());
    }

    #[test]
    fn continuation_starts_after_previous_file_and_reports_the_seam() {
        let now = Instant::now();
        // Seamless: previous file ended at 110, playlist still has it.
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        t.continue_after(110);
        let a = t.ingest(&playlist(105, 8, &[]), now);
        assert_eq!(downloads(&a), [111, 112]);
        assert!(missing(&a).is_empty());
        // Seam with loss: 111 and 112 rolled off before the new file started.
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        t.continue_after(110);
        let a = t.ingest(&playlist(113, 3, &[]), now);
        assert_eq!(missing(&a), [111, 112]);
        assert_eq!(downloads(&a), [113, 114, 115]);
    }

    #[test]
    fn lowest_pending_tracks_unsettled_segments() {
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        let now = Instant::now();
        t.ingest(&playlist(1, 3, &[]), now);
        assert_eq!(t.lowest_pending(), Some((0, 1)));
        t.mark_verified((0, 2));
        assert_eq!(t.lowest_pending(), Some((0, 1)));
        t.mark_verified((0, 1));
        assert_eq!(t.lowest_pending(), Some((0, 3)));
        t.mark_verified((0, 3));
        assert_eq!(t.lowest_pending(), None);
    }

    #[test]
    fn stop_scheduling_blocks_new_work() {
        let mut t = SegmentTracker::new(0, false, Duration::from_secs(60));
        let now = Instant::now();
        t.ingest(&playlist(1, 2, &[]), now);
        t.stop_scheduling();
        assert!(downloads(&t.ingest(&playlist(1, 4, &[]), now)).is_empty());
        assert_eq!(t.scheduled_secs(), 4.0);
    }
}
