//! Seeded fuzzing of everything that parses untrusted input: playlists
//! (master + media), the segment tracker fed with those playlists, MPEG-TS
//! and MP4 scanners, the journal reader and the CLI value parsers.
//!
//! Runs on stable as part of `cargo test`. Each target gets
//! `KICKCAPTURE_FUZZ_ITERS` cases (default 4000) from `KICKCAPTURE_FUZZ_SEED`
//! (default fixed, so CI-style runs are reproducible). For a long soak:
//!
//! ```text
//! KICKCAPTURE_FUZZ_ITERS=1000000 KICKCAPTURE_FUZZ_SEED=$RANDOM cargo test --release --test fuzz_tests
//! ```
//!
//! A failing case is printed with its seed and index, so it can be replayed.

use std::{
    io::Cursor,
    panic::{AssertUnwindSafe, catch_unwind},
    time::{Duration, Instant},
};

use kickcapture_core::{
    assembler::{check_ts, walk_boxes},
    hls::{Playlist, parse, parse_media_playlist},
    inspect::{inspect_mp4, inspect_ts},
    segments::SegmentTracker,
    storage::Journal,
    stream::{qualities_from_master, select_quality},
    util::{parse_duration, parse_size},
};
use url::Url;

const MASTER: &str = include_str!("fixtures/master.m3u8");
const MEDIA: &str = include_str!("fixtures/media.m3u8");
const LOW_LATENCY: &str = include_str!("fixtures/low_latency.m3u8");

const TAGS: &[&str] = &[
    "#EXTM3U",
    "#EXT-X-VERSION:7",
    "#EXT-X-TARGETDURATION:",
    "#EXT-X-MEDIA-SEQUENCE:",
    "#EXT-X-DISCONTINUITY-SEQUENCE:",
    "#EXT-X-DISCONTINUITY",
    "#EXT-X-ENDLIST",
    "#EXT-X-GAP",
    "#EXT-X-PLAYLIST-TYPE:EVENT",
    "#EXT-X-PART-INF:PART-TARGET=",
    "#EXTINF:",
    "#EXT-X-BYTERANGE:",
    "#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"",
    "#EXT-X-KEY:METHOD=AES-128,URI=\"key\",IV=0x",
    "#EXT-X-KEY:METHOD=NONE",
    "#EXT-X-PREFETCH:",
    "#EXT-X-PREFETCH-DISCONTINUITY",
    "#EXT-X-PROGRAM-DATE-TIME:",
    "#EXT-X-STREAM-INF:BANDWIDTH=",
    "#EXT-X-STREAM-INF:RESOLUTION=",
    "#EXT-X-STREAM-INF:FRAME-RATE=",
    "#EXT-X-STREAM-INF:CODECS=\"",
    "#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"g\",NAME=\"",
    "#EXT-X-SESSION-DATA:DATA-ID=\"x\",VALUE=\"",
];

const VALUES: &[&str] = &[
    "",
    "0",
    "-1",
    "1.5",
    "NaN",
    "inf",
    "-inf",
    "1e308",
    "18446744073709551615",
    "18446744073709551616",
    "9223372036854775807",
    "4294967296@18446744073709551615",
    "10@5",
    "@",
    "1920x",
    "x1080",
    "99999999999x99999999999",
    "\"",
    "\"unterminated",
    ",,,,",
    "=\"=\"=",
    "seg.ts",
    "javascript:alert(1)",
    "file:///etc/passwd",
    "//evil.example/x.ts",
    "../../../../x.ts",
    "data:video/mp2t;base64,R0c=",
    "ü\u{202e}🎥",
];

struct Fuzz {
    seed: u64,
    iters: u64,
}

impl Fuzz {
    fn from_env() -> Self {
        let get = |k: &str| std::env::var(k).ok().and_then(|v| v.parse().ok());
        Self { seed: get("KICKCAPTURE_FUZZ_SEED").unwrap_or(0x6b69_636b), iters: get("KICKCAPTURE_FUZZ_ITERS").unwrap_or(4000) }
    }

    /// Runs `case` for every iteration with its own RNG; reports the seed,
    /// index and input of the first panic.
    fn run<T: std::fmt::Debug>(&self, target: &str, generate: impl Fn(&mut fastrand::Rng) -> T, case: impl Fn(&T)) {
        let started = Instant::now();
        for i in 0..self.iters {
            let mut rng = fastrand::Rng::with_seed(self.seed ^ i.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let input = generate(&mut rng);
            if catch_unwind(AssertUnwindSafe(|| case(&input))).is_err() {
                panic!("{target}: panic at case {i} (KICKCAPTURE_FUZZ_SEED={}):\n{input:?}", self.seed);
            }
        }
        // Linear-time parsers: a pathological slowdown is a bug too.
        let budget = Duration::from_secs(60) * (self.iters.div_ceil(4000) as u32);
        assert!(started.elapsed() < budget, "{target}: {} cases took {:?}", self.iters, started.elapsed());
    }
}

fn pick<'a>(rng: &mut fastrand::Rng, xs: &[&'a str]) -> &'a str {
    xs[rng.usize(..xs.len())]
}

/// A playlist built from tag soup, or a mutated real-world fixture.
fn playlist_text(rng: &mut fastrand::Rng) -> String {
    let mut lines: Vec<String> = if rng.u8(..4) == 0 {
        let mut v = vec!["#EXTM3U".to_owned()];
        for _ in 0..rng.usize(..40) {
            match rng.u8(..3) {
                0 => v.push(format!("{}{}", pick(rng, TAGS), pick(rng, VALUES))),
                1 => v.push(format!("{}{}", pick(rng, VALUES), rng.u32(..))),
                _ => v.push(format!("seg{}.ts", rng.u64(..))),
            }
        }
        v
    } else {
        let base = [MASTER, MEDIA, LOW_LATENCY][rng.usize(..3)];
        base.lines().map(str::to_owned).collect()
    };
    for _ in 0..rng.usize(1..6) {
        if lines.is_empty() {
            lines.push(String::new());
        }
        let at = rng.usize(..lines.len());
        match rng.u8(..8) {
            0 => {
                lines.remove(at);
            }
            1 => {
                let l = lines[at].clone();
                lines.insert(at, l);
            }
            2 => {
                let other = rng.usize(..lines.len());
                lines.swap(at, other);
            }
            3 => lines.insert(at, format!("{}{}", pick(rng, TAGS), pick(rng, VALUES))),
            4 => {
                // Replace the first number on the line with an extreme value.
                let l = &lines[at];
                if let Some(start) = l.find(|c: char| c.is_ascii_digit()) {
                    let end = l[start..].find(|c: char| !c.is_ascii_digit() && c != '.').map_or(l.len(), |e| start + e);
                    lines[at] = format!("{}{}{}", &l[..start], pick(rng, VALUES), &l[end..]);
                }
            }
            5 => {
                // Truncate mid-line (a cut-off response).
                let l = &mut lines[at];
                let cut = rng.usize(..=l.len());
                let cut = (0..=cut).rev().find(|&c| l.is_char_boundary(c)).unwrap_or(0);
                l.truncate(cut);
                lines.truncate(at + 1);
            }
            6 => {
                let mut bytes = lines[at].clone().into_bytes();
                for _ in 0..rng.usize(1..4) {
                    let b = rng.u8(..);
                    let pos = rng.usize(..=bytes.len());
                    bytes.insert(pos, b);
                }
                lines[at] = String::from_utf8_lossy(&bytes).into_owned();
            }
            _ => lines[at] = lines[at].replace(':', ":\t ").replace(',', ",,"),
        }
    }
    let sep = if rng.bool() { "\n" } else { "\r\n" };
    lines.join(sep)
}

#[test]
fn playlists_never_panic_and_stay_consistent() {
    let base = Url::parse("https://cdn.example.com/live/master.m3u8").unwrap();
    Fuzz::from_env().run("playlist", playlist_text, |text| {
        match parse(text, &base) {
            Ok(Playlist::Master(m)) => {
                let qualities = qualities_from_master(&m);
                for spec in ["best", "worst", "720p60", "1080p60,360p30", "audio_only", ""] {
                    if let Ok(q) = select_quality(&qualities, spec) {
                        assert!(qualities.iter().any(|x| std::ptr::eq(x, q)));
                    }
                }
                for q in &qualities {
                    let _ = q.describe();
                }
            }
            Ok(Playlist::Media(_)) | Err(_) => {}
        }
        let Ok(pl) = parse_media_playlist(text, &base) else { return };
        for w in pl.segments.windows(2) {
            assert!(w[1].sequence > w[0].sequence, "sequences must increase: {} then {}", w[0].sequence, w[1].sequence);
        }
        for s in &pl.segments {
            assert!(matches!(s.uri.scheme(), "http" | "https"), "non-http segment URI accepted: {}", s.uri);
            assert!(s.duration.is_finite() && s.duration >= 0.0, "bad duration {}", s.duration);
        }
        assert!(pl.target_duration.is_finite());
        // The tracker must cope with whatever the parser lets through,
        // including the same playlist twice and a restart.
        let mut tracker = SegmentTracker::new(0, true, Duration::from_secs(5));
        let now = Instant::now();
        let first = tracker.ingest(&pl, now);
        let again = tracker.ingest(&pl, now + Duration::from_secs(1));
        assert!(again.len() <= first.len() + pl.segments.len() + pl.prefetch.len());
        let _ = tracker.lowest_pending();
        let _ = tracker.finish();
    });
}

fn media_bytes(rng: &mut fastrand::Rng) -> Vec<u8> {
    let mut v = Vec::new();
    match rng.u8(..3) {
        // Plausible MPEG-TS: sync bytes with random payloads.
        0 => {
            for _ in 0..rng.usize(..40) {
                let mut p = [0u8; 188];
                rng.fill(&mut p);
                p[0] = 0x47;
                v.extend_from_slice(&p);
            }
        }
        // Plausible MP4: boxes with random (often lying) sizes.
        1 => {
            for _ in 0..rng.usize(..12) {
                let size: u32 = match rng.u8(..5) {
                    0 => 0,
                    1 => 1,
                    2 => u32::MAX,
                    _ => rng.u32(8..512),
                };
                v.extend_from_slice(&size.to_be_bytes());
                v.extend_from_slice(pick(rng, &["ftyp", "moov", "moof", "mdat", "styp", "sidx", "free", "\0\0\0\0"]).as_bytes());
                if size == 1 {
                    v.extend_from_slice(&rng.u64(..).to_be_bytes());
                }
                for _ in 0..rng.usize(..64) {
                    v.push(rng.u8(..));
                }
            }
        }
        _ => {
            for _ in 0..rng.usize(..4096) {
                v.push(rng.u8(..));
            }
        }
    }
    // Random corruption on top.
    for _ in 0..rng.usize(..8) {
        if v.is_empty() {
            break;
        }
        let i = rng.usize(..v.len());
        v[i] = rng.u8(..);
    }
    if rng.u8(..4) == 0 {
        v.truncate(rng.usize(..=v.len()));
    }
    v
}

#[test]
fn media_scanners_never_panic() {
    Fuzz::from_env().run("media", media_bytes, |bytes| {
        if let Ok(n) = check_ts(bytes) {
            assert!(n * 188 <= bytes.len());
        }
        let _ = walk_boxes(bytes);
        let _ = inspect_ts(Cursor::new(bytes));
        let _ = inspect_mp4(Cursor::new(bytes));
    });
}

#[test]
fn journal_reader_survives_corruption() {
    const GOOD: &[&str] = &[
        r#"{"type":"segment","epoch":0,"sequence":1000,"filename":"E00-000000001000.ts","duration":2.0,"size":3760,"checksum":"ab","status":"verified"}"#,
        r#"{"type":"missing","epoch":0,"sequence":1001,"reason":"x","detected_at":"2026-11-20T00:32:42Z"}"#,
        r#"{"type":"appended","epoch":0,"sequence":1000,"end":3760}"#,
        r#"{"type":"epoch","epoch":1,"reason":"reset"}"#,
    ];
    let dir = tempfile::tempdir().unwrap();
    let fuzz = Fuzz { iters: Fuzz::from_env().iters / 8, ..Fuzz::from_env() };
    let counter = std::sync::atomic::AtomicU64::new(0);
    fuzz.run(
        "journal",
        |rng| {
            let mut text = String::new();
            for _ in 0..rng.usize(..12) {
                let mut line = pick(rng, GOOD).to_owned();
                if rng.u8(..3) == 0 {
                    let cut = rng.usize(..line.len());
                    line.truncate(cut);
                }
                if rng.u8(..5) == 0 {
                    line = line.replace("1000", pick(rng, VALUES));
                }
                text.push_str(&line);
                if rng.u8(..6) != 0 {
                    text.push('\n');
                }
            }
            text
        },
        |text| {
            let n = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = dir.path().join(format!("j{n}.ndjson"));
            std::fs::write(&path, text).unwrap();
            let _ = Journal::read_all(&path);
            // Opening repairs a torn tail; the result must then read cleanly.
            if Journal::open(&path).is_ok() {
                let _ = Journal::read_all(&path);
            }
        },
    );
}

#[test]
fn value_parsers_never_panic() {
    Fuzz::from_env().run(
        "values",
        |rng| {
            let mut s = String::new();
            for _ in 0..rng.usize(..4) {
                s.push_str(pick(rng, &["", "1", "90", "1.5", "-3", "18446744073709551615", "1e9", " ", "h", "m", "s", "ms", "GB", "MiB", "k", "TB", ":", "NaN", "inf", "1h30m", "00:10:00"]));
            }
            s
        },
        |s| {
            let _ = parse_duration(s);
            let _ = parse_size(s);
        },
    );
}
