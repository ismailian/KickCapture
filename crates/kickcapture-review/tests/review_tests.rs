//! The review server over real HTTP: token, host check, JSON-only changes,
//! range requests.

use std::path::Path;

use kickcapture_clips::{
    ClipInfo,
    review::{Decision, Review},
};
use kickcapture_review::ReviewServer;
use tokio_util::sync::CancellationToken;

fn clip(rec: &Path, id: &str) -> std::path::PathBuf {
    let dir = rec.join("clips").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let info = ClipInfo {
        version: 1,
        index: id.parse().unwrap(),
        file: "clip.ts".into(),
        channel: "xqc".into(),
        title: Some("chill stream".into()),
        category: None,
        recording_id: "rec".into(),
        recording_started_at: None,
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
        chat_top: vec!["kekw".into()],
        chat_sample: vec![],
        segments: vec![(0, 5)],
        original: None,
        ai: None,
    };
    std::fs::write(dir.join("clip.json"), serde_json::to_vec(&info).unwrap()).unwrap();
    std::fs::write(dir.join("clip.ts"), b"ts").unwrap();
    dir
}

#[tokio::test]
async fn review_page_reads_saves_and_streams() {
    let tmp = tempfile::tempdir().unwrap();
    let c1 = clip(tmp.path(), "01");
    clip(tmp.path(), "02");
    // A rendered Short, newer than the clip.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let video: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(c1.join("short.mp4"), &video).unwrap();
    let stop = CancellationToken::new();
    let server = ReviewServer::start(tmp.path(), 0, None, stop.clone()).await.unwrap();
    let base = server.url.clone();
    let http = reqwest::Client::new();

    let page = http.get(&base).send().await.unwrap();
    assert_eq!(page.status(), 200);
    assert!(page.headers()["content-security-policy"].to_str().unwrap().contains("default-src 'none'"));
    assert!(page.text().await.unwrap().contains("Clip review"));
    // Without the token, or under another host name: nothing.
    let root = format!("http://{}/", server.addr);
    assert_eq!(http.get(&root).send().await.unwrap().status(), 404);
    let rebound = http.get(&base).header("Host", "evil.example").send().await.unwrap();
    assert_eq!(rebound.status(), 403);

    let list: serde_json::Value = http.get(format!("{base}api/clips")).send().await.unwrap().json().await.unwrap();
    assert_eq!(list["channel"], "xqc");
    assert_eq!(list["clips"].as_array().unwrap().len(), 2);
    assert_eq!(list["clips"][0]["media"], serde_json::json!(["short.mp4"]));
    assert_eq!(list["clips"][1]["media"], serde_json::json!([]));
    assert_eq!(list["clips"][0]["review"]["decision"], "pending");

    // Saving: JSON only, known clips only.
    let ok = http
        .post(format!("{base}api/clips/01"))
        .json(&serde_json::json!({"decision": "keep", "title": "  My title ", "description": null}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let r = Review::load(&c1).unwrap();
    assert_eq!((r.decision, r.title.as_deref()), (Decision::Keep, Some("My title")));
    let form = http
        .post(format!("{base}api/clips/02"))
        .header("Content-Type", "text/plain")
        .body(r#"{"decision":"discard"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(form.status(), 415, "a cross-site form post is refused");
    for bad in ["99", "..", "0a"] {
        let s = http.post(format!("{base}api/clips/{bad}")).json(&serde_json::json!({"decision": "keep"})).send().await.unwrap().status();
        assert!(s == 404 || s == 400, "{bad}: {s}");
    }

    // Seeking in the video.
    let part = http.get(format!("{base}media/01/short.mp4")).header("Range", "bytes=10-19").send().await.unwrap();
    assert_eq!(part.status(), 206);
    assert_eq!(part.headers()["content-range"], "bytes 10-19/1000");
    assert_eq!(part.bytes().await.unwrap().to_vec(), video[10..20]);
    assert_eq!(http.get(format!("{base}media/01/short.mp4")).send().await.unwrap().bytes().await.unwrap().len(), 1000);
    assert_eq!(http.get(format!("{base}media/01/clip.json")).send().await.unwrap().status(), 404);
    assert_eq!(http.get(format!("{base}media/02/preview.mp4")).send().await.unwrap().status(), 404, "no FFmpeg: no preview");

    stop.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(5), server.wait()).await.unwrap();
}
