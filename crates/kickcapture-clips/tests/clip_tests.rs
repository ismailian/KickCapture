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
    ClipOptions { detect: DetectOptions { min_gap: 15.0, pre: 6.0, post: 4.0, min_len: 6.0, ..DetectOptions::default() }, force: false, snap: None, ai: None }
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

    let o = ClipOptions { detect: DetectOptions { min_gap: 10.0, chat_lag: 4.0, ..opts().detect }, force: false, snap: None, ai: None };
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

    let report = make_clips(tmp.path(), &ClipOptions { detect: opts().detect, force: false, snap: None, ai: None }).unwrap();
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

mod transcription {
    use kickcapture_clips::transcript::{
        ClipTranscript, Phrase, RawTranscript, SUBTITLES_FILE, SnapOptions, TimedWord, TranscriptionJob,
    };

    use super::*;

    const SNAP: SnapOptions = SnapOptions { max_shift: 8.0, max_len: 60.0 };

    /// A recording with its clips; returns the recording bytes and clip 01's dir.
    fn clipped(tmp: &Path) -> (Vec<u8>, PathBuf) {
        let rec = recording(tmp, &[]);
        let report = make_clips(tmp, &opts()).unwrap();
        (rec, report.clips[0].0.clone())
    }

    #[test]
    fn prepares_the_clip_audio_with_context() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, clip) = clipped(tmp.path());
        let info = ClipInfo::load(&clip).unwrap();

        let plain = TranscriptionJob::prepare(&clip, 0.0).unwrap();
        assert_eq!(plain.audio.sample_rate, 48_000);
        assert_eq!(plain.audio.start, info.start);
        assert!((plain.audio.duration() - info.duration).abs() < 0.1, "{} vs {}", plain.audio.duration(), info.duration);

        let wide = TranscriptionJob::prepare(&clip, 5.0).unwrap();
        assert!(wide.audio.start <= info.start - 4.0 && wide.audio.start >= info.start - 6.0, "{}", wide.audio.start);
        assert!(wide.audio.duration() >= info.duration + 9.0, "{}", wide.audio.duration());
        // The burst at 20-23 s is in the audio, loud, at the right place.
        let at = |t: f64| {
            let i = ((t - wide.audio.start) * 48_000.0) as usize;
            wide.audio.samples[i..i + 4800].iter().map(|s| s * s).sum::<f32>() / 4800.0
        };
        assert!(at(21.0) > 100.0 * at(info.start.max(1.0) - 1.0), "burst louder than the lead-in");
    }

    #[test]
    fn a_cut_sentence_moves_the_cut_and_writes_subtitles() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, clip) = clipped(tmp.path());
        let before = ClipInfo::load(&clip).unwrap();
        let job = TranscriptionJob::prepare(&clip, 8.0).unwrap();
        let a0 = job.audio.start;
        // A sentence starts 3 s before the clip and runs into it.
        let raw = RawTranscript {
            model: "whisper-1".into(),
            language: Some("english".into()),
            text: "So listen to this. No way!".into(),
            phrases: vec![
                Phrase { start: before.start - 3.0 - a0, end: before.start + 1.5 - a0, text: "So listen to this.".into() },
                Phrase { start: before.peak - a0, end: before.peak + 1.0 - a0, text: "No way!".into() },
            ],
            words: vec![TimedWord { start: before.peak - a0, end: before.peak + 0.4 - a0, word: "No".into() }],
            timed: true,
        };

        let report = job.finish(raw, Some(SNAP)).unwrap();

        let (old_s, _, new_s, new_e) = report.snapped.expect("re-cut");
        assert_eq!(old_s, before.start);
        assert!(new_s <= before.start - 3.0 && new_s >= before.start - 6.0, "{new_s}");
        assert_eq!(new_e, before.end, "the end did not need to move");
        let after = ClipInfo::load(&clip).unwrap();
        assert_eq!(after.original, Some((before.start, before.end)));
        assert_eq!((after.start, after.end), (new_s, new_e));
        assert!(after.segments.len() > before.segments.len());
        // Still byte-exact: the new first segment's offset in the recording.
        let first = after.segments[0].1;
        let offset: usize = (0..first).map(|s| std::fs::metadata(format!("{FIXTURE}/seg{s:03}.ts")).unwrap().len() as usize).sum();
        let bytes = std::fs::read(clip.join(CLIP_FILE)).unwrap();
        assert_eq!(bytes[..], rec[offset..offset + bytes.len()]);

        let t = ClipTranscript::load(&clip).unwrap().unwrap();
        assert!(t.timestamps);
        assert_eq!(t.phrases.len(), 2);
        let shift = before.start - 3.0 - new_s;
        assert!((t.phrases[0].start - shift).abs() < 1e-6, "clip-relative times: {}", t.phrases[0].start);
        assert!((t.words[0].start - (before.peak - new_s)).abs() < 1e-6);
        assert_eq!(t.text, "So listen to this. No way!");
        let srt = std::fs::read_to_string(clip.join(SUBTITLES_FILE)).unwrap();
        assert!(srt.contains("So listen to this.") && srt.contains(" --> "), "{srt}");
    }

    #[test]
    fn snapping_again_gives_the_same_cut() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, clip) = clipped(tmp.path());
        let first = ClipInfo::load(&clip).unwrap();
        let run = |clip: &Path| {
            let job = TranscriptionJob::prepare(clip, 8.0).unwrap();
            let a0 = job.audio.start;
            // The same sentence, across the *original* start, every time.
            let raw = RawTranscript {
                model: "whisper-1".into(),
                text: "So listen to this.".into(),
                phrases: vec![Phrase { start: first.start - 3.0 - a0, end: first.start + 1.5 - a0, text: "So listen to this.".into() }],
                ..RawTranscript::default()
            };
            job.finish(raw, Some(SNAP)).unwrap();
            ClipInfo::load(clip).unwrap()
        };
        let once = run(&clip);
        let twice = run(&clip);
        assert!(once.start < first.start);
        assert_eq!((twice.start, twice.end), (once.start, once.end), "no ratchet");
        assert_eq!(twice.original, Some((first.start, first.end)));

        // A transcript with no cut sentence puts the clip back to its first cut.
        let job = TranscriptionJob::prepare(&clip, 8.0).unwrap();
        let raw = RawTranscript {
            model: "whisper-1".into(),
            text: "Hi.".into(),
            phrases: vec![Phrase { start: first.peak - job.audio.start, end: first.peak + 1.0 - job.audio.start, text: "Hi.".into() }],
            ..RawTranscript::default()
        };
        let report = job.finish(raw, Some(SNAP)).unwrap();
        assert!(report.snapped.is_none());
        let back = ClipInfo::load(&clip).unwrap();
        assert_eq!((back.start, back.end, back.original), (first.start, first.end, None));
    }

    #[test]
    fn text_only_models_change_nothing_but_the_transcript() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, clip) = clipped(tmp.path());
        let before_bytes = std::fs::read(clip.join(CLIP_FILE)).unwrap();
        std::fs::write(clip.join(SUBTITLES_FILE), "stale").unwrap();
        let job = TranscriptionJob::prepare(&clip, 0.0).unwrap();
        let raw = RawTranscript { model: "gpt-transcribe".into(), text: " No way! ".into(), ..RawTranscript::default() };

        let report = job.finish(raw, Some(SNAP)).unwrap();

        assert!(report.snapped.is_none());
        assert_eq!(std::fs::read(clip.join(CLIP_FILE)).unwrap(), before_bytes);
        let t = ClipTranscript::load(&clip).unwrap().unwrap();
        assert!(!t.timestamps && t.phrases.is_empty());
        assert_eq!(t.text, "No way!");
        assert!(!clip.join(SUBTITLES_FILE).exists(), "no subtitles without timestamps");
    }

    #[test]
    fn not_a_clip_or_a_foreign_clip_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, clip) = clipped(tmp.path());
        assert!(TranscriptionJob::prepare(tmp.path(), 0.0).is_err());
        let mut info = ClipInfo::load(&clip).unwrap();
        info.recording_id = "someone-else".into();
        std::fs::write(clip.join("clip.json"), serde_json::to_vec(&info).unwrap()).unwrap();
        let err = TranscriptionJob::prepare(&clip, 0.0).unwrap_err();
        assert!(err.to_string().contains("does not belong"), "{err}");
    }
}

mod stream_transcription {
    use kickcapture_clips::{
        stream::{PARTS_DIR, STREAM_TRANSCRIPT_FILE, StreamJob, StreamTranscript, TRANSCRIBE_RATE},
        transcript::{ClipTranscript, Phrase, RawTranscript, SUBTITLES_FILE, SnapOptions, TimedWord, TranscriptionJob},
    };

    use super::*;

    fn whisper(chunk_start: f64, phrases: &[(f64, f64, &str)]) -> RawTranscript {
        RawTranscript {
            model: "whisper-1".into(),
            language: Some("english".into()),
            text: String::new(),
            phrases: phrases.iter().map(|&(s, e, t)| Phrase { start: s - chunk_start, end: e - chunk_start, text: t.into() }).collect(),
            words: phrases
                .iter()
                .map(|&(s, e, t)| TimedWord { start: s - chunk_start, end: e - chunk_start, word: t.split(' ').next().unwrap().into() })
                .collect(),
            timed: true,
        }
    }

    #[test]
    fn chunks_resume_merge_and_give_clips_their_subtitles() {
        let tmp = tempfile::tempdir().unwrap();
        recording(tmp.path(), &[]);
        let job = StreamJob::open(tmp.path(), "whisper-1", Some("en"), 20.0, false).unwrap();
        let st = job.status();
        assert!(st.chunks >= 3, "60 s in chunks of at most 20 s: {st:?}");
        assert_eq!(st.pending.len(), st.chunks - st.silent);
        let mut covered = 0.0;
        for i in 0..st.chunks {
            let c = job.chunk(i);
            assert!(c.duration() <= 20.0 + 1e-9 && (c.start - covered).abs() < 1e-9, "contiguous: {c:?}");
            covered = c.end;
        }
        assert!((covered - 60.0).abs() < 1e-6);
        // 16 kHz audio of exactly the chunk.
        // The chunk with the moment at 20-23 s, and another one.
        let moment = *st.pending.iter().find(|&&i| (job.chunk(i).start..job.chunk(i).end).contains(&21.0)).unwrap();
        let p0 = *st.pending.iter().find(|&&i| i != moment).unwrap();
        let first = job.chunk(p0).clone();
        let audio = job.audio(p0).unwrap();
        assert!(((audio.len() as f64 / f64::from(TRANSCRIBE_RATE)) - first.duration()).abs() < 0.05, "{}", audio.len());

        // The first chunk is done, then the run is interrupted.
        job.save(p0, whisper(first.start, &[(first.start + 0.5, first.start + 1.0, "hello")])).unwrap();
        assert!(job.finish().is_err(), "chunks are missing");
        drop(job);
        let job = StreamJob::open(tmp.path(), "whisper-1", Some("en"), 20.0, false).unwrap();
        assert_eq!(job.status().pending.len(), st.pending.len() - 1, "the finished chunk is kept");
        // Another model needs --force.
        assert!(StreamJob::open(tmp.path(), "gpt-transcribe", None, 30.0, false).is_err());

        for i in job.status().pending {
            let c = job.chunk(i).clone();
            let mut phrases = vec![];
            if i == moment {
                // A sentence that runs into the moment, then a loop.
                let s0 = (c.start + 0.5).max(21.0 - 6.0);
                phrases.push((s0, 21.0, "so I walk in and"));
                phrases.push((21.0, 21.5, "no way"));
                phrases.push((21.5, 22.0, "no way"));
                phrases.push((22.0, 22.5, "No way!"));
            }
            job.save(i, whisper(c.start, &phrases)).unwrap();
        }
        let t = job.finish().unwrap();
        assert!(t.timestamps);
        assert_eq!(t.recording_id, "rec1");
        let texts: Vec<&str> = t.phrases.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(texts.iter().filter(|x| x.to_lowercase().starts_with("no way")).count(), 2, "the loop is cut: {texts:?}");
        assert!(tmp.path().join(STREAM_TRANSCRIPT_FILE).is_file() && tmp.path().join(PARTS_DIR).is_dir());
        assert_eq!(StreamTranscript::load(tmp.path()).unwrap().unwrap(), t);

        // Clips made now get their transcript from it, and sentence-aligned cuts.
        let snap = SnapOptions { max_shift: 8.0, max_len: 60.0 };
        let report = make_clips(tmp.path(), &ClipOptions { snap: Some(snap), ..opts() }).unwrap();
        assert!(report.transcribed >= 1, "{report:?}");
        let (dir, info) = report.clips.iter().find(|(_, i)| i.peak > 18.0 && i.peak < 24.0).expect("the 20 s moment");
        let ct = ClipTranscript::load(dir).unwrap().unwrap();
        assert!(ct.timestamps && ct.text.contains("so I walk in"), "{ct:?}");
        assert!(dir.join(SUBTITLES_FILE).is_file());
        let setup = t.phrases.iter().find(|p| p.text.starts_with("so I")).unwrap().start;
        assert!(info.start <= setup, "the clip holds the whole sentence: {} > {setup}", info.start);

        // A sentence cut by the clip start moves the cut, from the stream
        // transcript alone (no audio decoded, nothing sent).
        let (dir, info) = (dir.clone(), info.clone());
        let mut st = t.clone();
        st.phrases = vec![Phrase { start: info.start - 3.0, end: info.start + 1.5, text: "Wait for it.".into() }];
        st.words.clear();
        let r = TranscriptionJob::from_stream(&dir, &st, Some(snap)).unwrap();
        let (_, _, new_s, _) = r.snapped.expect("re-cut");
        assert!(new_s <= info.start - 3.0, "{new_s}");
        assert_eq!(ClipInfo::load(&dir).unwrap().original, Some((info.start, info.end)));
        assert_eq!(r.transcript.text, "Wait for it.");
        // A transcript of another recording is refused.
        st.recording_id = "other".into();
        assert!(TranscriptionJob::from_stream(&dir, &st, None).is_err());
    }

    #[test]
    fn text_only_chunks_are_timed_by_the_chunk() {
        // Long pieces: text timed by 30 s chunks is not a timeline.
        let tmp = tempfile::tempdir().unwrap();
        recording(tmp.path(), &[]);
        let job = StreamJob::open(tmp.path(), "gpt-transcribe", None, 30.0, false).unwrap();
        for i in job.status().pending {
            let raw = RawTranscript { model: "gpt-transcribe".into(), text: format!("chunk {i} text"), ..RawTranscript::default() };
            job.save(i, raw).unwrap();
        }
        let t = job.finish().unwrap();
        assert!(!t.timestamps && t.estimated);
        for (p, c) in t.phrases.iter().zip(&t.chunks) {
            assert_eq!((p.start, p.end), *c);
        }
        assert_eq!(make_clips(tmp.path(), &opts()).unwrap().transcribed, 0);

        // Short pieces cut at pauses: a timeline with estimated word times,
        // so clips get subtitles from any model.
        let tmp = tempfile::tempdir().unwrap();
        recording(tmp.path(), &[]);
        let job = StreamJob::open(tmp.path(), "gpt-transcribe", None, 12.0, false).unwrap();
        for i in job.status().pending {
            let raw = RawTranscript { model: "gpt-transcribe".into(), text: "no way he did that".into(), ..RawTranscript::default() };
            job.save(i, raw).unwrap();
        }
        let t = job.finish().unwrap();
        assert!(t.timestamps && t.estimated, "{t:?}");
        assert!(!t.words.is_empty());
        for w in t.words.windows(2) {
            assert!(w[0].start < w[1].start && w[0].end <= w[1].start + 1e-9, "words in order: {w:?}");
        }
        let report = make_clips(tmp.path(), &opts()).unwrap();
        assert!(report.transcribed >= 1, "{report:?}");
    }

}

#[test]
fn model_moments_become_clips_with_their_notes() {
    use kickcapture_clips::ai::AiMoment;
    let tmp = tempfile::tempdir().unwrap();
    recording(tmp.path(), &[]);
    // A calm moment the signals cannot see (the tone is steady at 30-40 s).
    let calm = AiMoment {
        start: 30.0,
        end: 40.0,
        peak: 36.0,
        category: "story".into(),
        score: 9,
        title: "The story nobody expected".into(),
        hook: "Wait for it".into(),
        summary: "He tells a story.".into(),
        reason: "Clear payoff.".into(),
        quote: "and then it happened".into(),
        sensitive: false,
        tags: vec!["story".into()],
        model: "gpt-6.2-sol".into(),
    };
    let o = ClipOptions { ai: Some(vec![calm.clone()]), ..opts() };
    let report = make_clips(tmp.path(), &o).unwrap();
    let (_, info) = report.clips.iter().find(|(_, i)| i.ai.is_some()).expect("the model's moment is a clip");
    assert_eq!(info.ai.as_ref().unwrap(), &calm);
    assert!(info.start <= 30.0 && info.end >= 40.0, "{} - {}", info.start, info.end);
    assert!(info.reasons().starts_with("story 9/10: The story nobody expected"), "{}", info.reasons());
    // The loud bursts the model did not pick still come out, ranked lower.
    assert!(report.clips.iter().any(|(_, i)| i.ai.is_none()));
    let index = std::fs::read_to_string(tmp.path().join(CLIPS_DIR).join("index.json")).unwrap();
    assert!(index.contains("The story nobody expected"));
}
