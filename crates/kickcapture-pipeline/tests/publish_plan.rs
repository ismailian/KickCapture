//! Which file of a clip is published, and with which texts.

use std::path::Path;

use kickcapture_clips::{
    CLIP_FILE, CLIP_INFO, ClipInfo,
    ai::AiMoment,
    review::{Decision, Review},
};
use kickcapture_pipeline::publish::clip_plan;

fn clip(dir: &Path, ai: Option<AiMoment>) {
    let info = ClipInfo {
        version: 1,
        index: 3,
        file: CLIP_FILE.into(),
        channel: "xqc".into(),
        title: Some("chill stream".into()),
        category: Some("Just Chatting".into()),
        recording_id: "rec".into(),
        recording_started_at: Some("2026-11-20T18:00:00Z".parse().unwrap()),
        start: 10.0,
        end: 40.0,
        duration: 30.0,
        peak: 30.0,
        wall_start: None,
        score: 3.5,
        audio_score: 2.0,
        chat_score: 2.0,
        loudness_above_baseline_db: 12.0,
        chat_ratio: 3.0,
        chat_messages: 40,
        chat_top: vec![],
        chat_sample: vec![],
        segments: vec![(0, 5)],
        original: None,
        ai,
    };
    std::fs::write(dir.join(CLIP_INFO), serde_json::to_vec(&info).unwrap()).unwrap();
    std::fs::write(dir.join(CLIP_FILE), b"ts").unwrap();
}

fn moment() -> AiMoment {
    AiMoment {
        start: 10.0,
        end: 40.0,
        peak: 30.0,
        category: "funny".into(),
        score: 8,
        title: "He did NOT expect that".into(),
        hook: "Wait for it".into(),
        summary: "The streamer gets surprised.".into(),
        reason: String::new(),
        quote: String::new(),
        sensitive: false,
        tags: vec!["funny".into(), "xqc".into()],
        model: "gpt-6.2-sol".into(),
    }
}

#[test]
fn clips_publish_their_best_file_and_texts() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    clip(d, None);
    // Nothing rendered: clip.ts with the fallback headline.
    let p = clip_plan(d, "auto").unwrap();
    assert_eq!(p.item.files, ["clip.ts"]);
    assert!(!p.vertical);
    assert_eq!(p.item.values.render("{headline} | {channel}"), "chill stream (clip 03) | xqc");
    assert!(clip_plan(d, "short").is_err(), "--file short needs a render");

    // Rendered after the cut, with the model's notes: the Short, its title and tags.
    clip(d, Some(moment()));
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(d.join("short.mp4"), b"mp4").unwrap();
    let p = clip_plan(d, "auto").unwrap();
    assert_eq!(p.item.files, ["short.mp4"]);
    assert!(p.vertical);
    assert_eq!(p.item.values.render("{headline} | {channel}"), "He did NOT expect that | xqc");
    assert_eq!(p.item.values.render("{summary}"), "The streamer gets surprised.");
    assert_eq!(p.tags, ["funny", "xqc"]);
    assert_eq!(clip_plan(d, "raw").unwrap().item.files, ["clip.ts"]);

    // Your title from the review page wins.
    Review { decision: Decision::Keep, title: Some("My title".into()), ..Review::default() }.save(d).unwrap();
    assert_eq!(clip_plan(d, "auto").unwrap().item.values.headline, "My title");

    // Re-cut after rendering: the stale render is not uploaded.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(d.join(CLIP_FILE), b"re-cut").unwrap();
    assert_eq!(clip_plan(d, "auto").unwrap().item.files, ["clip.ts"]);
}
