//! End to end on a synthetic stream (tests/fixtures/bursts, made with
//! FFmpeg): 60 s of H.264 + AAC in 2 s HLS segments, a quiet tone with loud
//! bursts at 20-23 s and 44-46 s.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use kickcapture_clips::{
    CLIP_FILE, CLIPS_DIR, ClipInfo, ClipOptions, Error, audio,
    clips::list_clips,
    detect::DetectOptions,
    make_clips,
    timeline::Timeline,
};
use kickcapture_core::{
    hls::MediaType,
    kick::chat::{CHAT_FILE, ChatLine},
    recorder::RecordingStatus,
    storage::{Manifest, MissingRecord, OutputRecord, SegmentRecord},
};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bursts");
const SEGMENTS: u64 = 30;

fn start_wall() -> DateTime<Utc> {
    "2026-11-20T18:00:00Z".parse().unwrap()
}

/// A finished recording made of the fixture segments, optionally without
/// some of them (missing segments).
fn recording(dir: &Path, skip: &[u64]) -> Vec<u8> {
    let mut m = Manifest::default();
    m.channel = "synthetic".into();
    m.recording_id = "rec1".into();
    m.title = Some("Test stream".into());
    m.category = Some("Just Chatting".into());
    m.started_at = Some(start_wall());
    m.status = if skip.is_empty() { RecordingStatus::Completed } else { RecordingStatus::Interrupted };
    m.media_type = Some(MediaType::Mpegts);
    let mut out = Vec::new();
    for seq in 0..SEGMENTS {
        let wall = start_wall() + Duration::seconds(2 * seq as i64);
        if skip.contains(&seq) {
            m.missing_segments.push(MissingRecord { epoch: 0, sequence: seq, reason: "test".into(), detected_at: wall });
            continue;
        }
        let bytes = std::fs::read(format!("{FIXTURE}/seg{seq:03}.ts")).unwrap();
        m.segments.push(SegmentRecord {
            epoch: 0,
            sequence: seq,
            filename: format!("E00-{seq:012}.ts"),
            duration: 2.0,
            size: bytes.len() as u64,
            checksum: String::new(),
            status: "verified".into(),
            discontinuity: false,
            init: None,
            program_date_time: Some(wall.to_rfc3339()),
        });
        out.extend_from_slice(&bytes);
    }
    std::fs::write(dir.join("recording.ts"), &out).unwrap();
    m.outputs = vec![OutputRecord { filename: "recording.ts".into(), size: out.len() as u64, segments: 30, verified: true }];
    m.total_bytes = out.len() as u64;
    m.save(&dir.join("manifest.json")).unwrap();
    out
}

fn opts() -> ClipOptions {
    ClipOptions { detect: DetectOptions { min_gap: 15.0, pre: 6.0, post: 4.0, min_len: 6.0, ..DetectOptions::default() }, force: false }
}

fn clip_bytes(dir: &Path) -> Vec<u8> {
    std::fs::read(dir.join(CLIP_FILE)).unwrap()
}

#[test]
fn audio_is_decoded_onto_the_stream_timeline() {
    let tmp = tempfile::tempdir().unwrap();
    recording(tmp.path(), &[]);
    let t = Timeline::load(tmp.path()).unwrap();
    assert_eq!(t.spans.len(), 30);
    assert!((t.duration - 60.0).abs() < 1e-9);
    let l = audio::loudness(&t).unwrap();
    assert_eq!(l.len(), 120);
    // Mean of the two half-second bins of second `s`, as dB.
    let at = |s: usize| {
        let e: f64 = l[2 * s..2 * s + 2].iter().map(|&d| 10f64.powf(f64::from(d) / 10.0)).sum::<f64>() / 2.0;
        10.0 * e.log10()
    };
    // Reference: FFmpeg `astats` RMS level per second of the same fixture.
    for (s, ffmpeg_db) in [(5, -58.47), (10, -57.80), (21, -20.41), (22, -20.14), (30, -57.86), (45, -20.37), (55, -57.94)] {
        assert!((at(s) - ffmpeg_db).abs() < 1.5, "second {s}: {:.2} dB, FFmpeg {ffmpeg_db} dB", at(s));
    }
}

#[test]
fn loud_moments_become_lossless_segment_aligned_clips() {
    let tmp = tempfile::tempdir().unwrap();
    let rec = recording(tmp.path(), &[]);
    let report = make_clips(tmp.path(), &opts()).unwrap();

    assert_eq!(report.clips.len(), 2, "{:#?}", report.clips);
    assert_eq!(report.chat_messages, 0);
    let (dir1, c1) = &report.clips[0];
    let (_, c2) = &report.clips[1];
    assert!((19.0..24.0).contains(&c1.peak), "{}", c1.peak);
    assert!((43.0..47.0).contains(&c2.peak), "{}", c2.peak);
    assert!(c1.start <= c1.peak && c1.peak <= c1.end);
    assert!(c1.loudness_above_baseline_db > 15.0, "{}", c1.loudness_above_baseline_db);
    assert_eq!(dir1.file_name().unwrap(), "01");

    // The clip is exactly its segments, byte for byte, starting on a TS packet.
    for (dir, info) in &report.clips {
        let bytes = clip_bytes(dir);
        let first = info.segments[0].1;
        let offset: usize = (0..first).map(|s| std::fs::metadata(format!("{FIXTURE}/seg{s:03}.ts")).unwrap().len() as usize).sum();
        assert_eq!(bytes[..], rec[offset..offset + bytes.len()]);
        assert_eq!(bytes[0], 0x47);
        assert_eq!(info.start, first as f64 * 2.0);
        assert!((info.duration - info.segments.len() as f64 * 2.0).abs() < 1e-9);
        assert_eq!(info.wall_start, Some(start_wall() + Duration::seconds(first as i64 * 2)));
        assert_eq!(&ClipInfo::load(dir).unwrap(), info);
    }
    assert_eq!(list_clips(tmp.path()).unwrap().len(), 2);
    assert!(tmp.path().join(CLIPS_DIR).join("index.json").is_file());
}

#[test]
fn existing_clips_are_kept_unless_forced() {
    let tmp = tempfile::tempdir().unwrap();
    recording(tmp.path(), &[]);
    make_clips(tmp.path(), &opts()).unwrap();
    let marker = tmp.path().join(CLIPS_DIR).join("01").join("notes.txt");
    std::fs::write(&marker, "reviewed").unwrap();

    let err = make_clips(tmp.path(), &opts()).unwrap_err();
    assert!(err.to_string().contains("--force"), "{err}");
    assert!(marker.exists(), "a refused run changes nothing");

    make_clips(tmp.path(), &ClipOptions { force: true, ..opts() }).unwrap();
    assert!(!marker.exists());
    assert_eq!(list_clips(tmp.path()).unwrap().len(), 2);
}

fn chat(dir: &Path, lines: &[ChatLine]) {
    let text: String = lines.iter().map(|l| serde_json::to_string(l).unwrap() + "\n").collect();
    std::fs::write(dir.join(CHAT_FILE), text).unwrap();
}

fn msg(at: DateTime<Utc>, n: usize, text: &str) -> ChatLine {
    ChatLine::Msg { at, recv: at, id: format!("m{n}"), user: format!("u{}", n % 17), text: text.into() }
}

#[test]
fn a_chat_reaction_finds_a_quiet_moment() {
    // Chat explodes at 18:00:38 (stream time 38 s), where the audio is calm.
    let tmp = tempfile::tempdir().unwrap();
    recording(tmp.path(), &[]);
    let w = start_wall();
    let mut lines = vec![ChatLine::Status { recv: w - Duration::seconds(5), connected: true, reason: None }];
    let mut n = 0;
    for s in (0..60).step_by(3) {
        n += 1;
        lines.push(msg(w + Duration::seconds(s), n, "hello"));
    }
    for k in 0..45 {
        n += 1;
        lines.push(msg(w + Duration::seconds(38 + k % 4), n, if k % 2 == 0 { "[emote:37226:KEKW]" } else { "LMAO no way" }));
    }
    lines.push(ChatLine::Status { recv: w + Duration::seconds(61), connected: false, reason: None });
    chat(tmp.path(), &lines);

    let o = ClipOptions { detect: DetectOptions { min_gap: 10.0, chat_lag: 4.0, ..opts().detect }, force: false };
    let report = make_clips(tmp.path(), &o).unwrap();

    assert_eq!(report.chat_messages, n);
    let chatty = report.clips.iter().map(|(_, c)| c).find(|c| c.chat_score > 1.0).expect("a chat-driven clip");
    // Reaction at 38-41 s, lag 4 s: the moment is shortly before.
    assert!((28.0..38.0).contains(&chatty.peak), "{}", chatty.peak);
    assert!(chatty.chat_messages >= 40, "{chatty:#?}");
    assert!(chatty.chat_top.iter().any(|t| t == "kekw"), "{:?}", chatty.chat_top);
    assert!(!chatty.chat_sample.is_empty());
}

#[test]
fn missing_segments_shift_nothing() {
    // Segments 5-7 (10-16 s) are missing: the recording is 54 s long, and the
    // second burst (44 s wall) is now at 38 s stream time.
    let tmp = tempfile::tempdir().unwrap();
    recording(tmp.path(), &[5, 6, 7]);
    let t = Timeline::load(tmp.path()).unwrap();
    assert!((t.duration - 54.0).abs() < 1e-9);
    assert_eq!(t.stream_time(start_wall() + Duration::seconds(45)), Some(39.0));
    assert_eq!(t.stream_time(start_wall() + Duration::seconds(12)), None, "inside the gap");

    let report = make_clips(tmp.path(), &ClipOptions { detect: opts().detect, force: false }).unwrap();
    let second = &report.clips.last().unwrap().1;
    assert!((37.0..41.0).contains(&second.peak), "{}", second.peak);
    // After the 6 s gap, wall time = stream time + 6 s.
    let expected = start_wall() + Duration::milliseconds(((second.start + 6.0) * 1000.0) as i64);
    assert_eq!(second.wall_start, Some(expected));
}

#[test]
fn unusable_recordings_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(matches!(make_clips(tmp.path(), &opts()), Err(Error::Recording(_))), "not a recording");

    recording(tmp.path(), &[]);
    // recording.ts no longer matches the manifest.
    let p: PathBuf = tmp.path().join("recording.ts");
    let mut bytes = std::fs::read(&p).unwrap();
    bytes.truncate(bytes.len() - 188);
    std::fs::write(&p, bytes).unwrap();
    let err = make_clips(tmp.path(), &opts()).unwrap_err();
    assert!(err.to_string().contains("does not match"), "{err}");
    assert!(!tmp.path().join(CLIPS_DIR).exists());
}
