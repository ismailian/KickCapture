//! Real FFmpeg runs on the synthetic stream of kickcapture-clips (skipped
//! when FFmpeg is not installed).

use std::path::Path;

use kickcapture_render::{
    Encoding, Error, Ffmpeg, Layout, Rect, RenderJob,
    captions::{CaptionStyle, Word, build_ass},
    render,
};
use tokio_util::sync::CancellationToken;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../kickcapture-clips/tests/fixtures/bursts");

/// A 10 s clip.ts made of five fixture segments.
fn clip(dir: &Path) {
    let mut bytes = Vec::new();
    for s in 10..15 {
        bytes.extend(std::fs::read(format!("{FIXTURE}/seg{s:03}.ts")).unwrap());
    }
    std::fs::write(dir.join("clip.ts"), bytes).unwrap();
}

/// Width, height and duration of a video file (via FFmpeg itself).
async fn probe(ff: &Ffmpeg, file: &Path) -> String {
    let out = tokio::process::Command::new(&ff.path).args(["-hide_banner", "-i"]).arg(file).output().await.unwrap();
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[tokio::test]
async fn renders_vertical_clips_with_captions() {
    let Ok(ff) = Ffmpeg::locate(None).await else {
        eprintln!("FFmpeg not installed: skipped");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    clip(tmp.path());
    let words: Vec<Word> =
        ["no", "way", "he", "did", "that"].iter().enumerate().map(|(i, t)| Word { start: 1.0 + i as f64 * 0.5, end: 1.4 + i as f64 * 0.5, text: (*t).into() }).collect();
    std::fs::write(tmp.path().join("captions.ass"), build_ass(&words, &[], 10.0, &CaptionStyle::default(), Some(("Wait for it", 3.0)))).unwrap();
    let cam = Rect { x: 0.7, y: 0.0, w: 0.3, h: 0.35 };
    let game = Rect { x: 0.1, y: 0.0, w: 0.8, h: 1.0 };
    let progress = std::sync::Mutex::new(Vec::new());
    for (layout, out) in [
        (Layout::Blur, "short.mp4"),
        (Layout::Split { facecam: cam, gameplay: game, top: 0.4 }, "split.mp4"),
        (Layout::Wide, "wide.mp4"),
    ] {
        let job = RenderJob {
            dir: tmp.path().to_path_buf(),
            input: "clip.ts".into(),
            captions: Some("captions.ass".into()),
            output: out.into(),
            layout: layout.clone(),
            encoding: Encoding { preset: "ultrafast".into(), ..Encoding::default() },
            duration: 10.0,
        };
        render(&ff, &job, &|p| progress.lock().unwrap().push(p), &CancellationToken::new()).await.unwrap();
        let info = probe(&ff, &tmp.path().join(out)).await;
        let (w, h) = layout.size();
        assert!(info.contains(&format!("{w}x{h}")), "{out}: {info}");
        assert!(info.contains("Audio: aac") && info.contains("Video: h264"), "{info}");
        assert!(info.contains("Duration: 00:00:1") || info.contains("Duration: 00:00:09"), "{info}");
        assert!(!tmp.path().join(format!("{out}.tmp")).exists());
    }
    let p = progress.lock().unwrap();
    assert_eq!(*p.last().unwrap(), 1.0);
}

#[tokio::test]
async fn failures_and_cancels_leave_nothing() {
    let Ok(ff) = Ffmpeg::locate(None).await else { return };
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("clip.ts"), b"not a video").unwrap();
    let job = RenderJob {
        dir: tmp.path().to_path_buf(),
        input: "clip.ts".into(),
        captions: None,
        output: "short.mp4".into(),
        layout: Layout::Blur,
        encoding: Encoding::default(),
        duration: 10.0,
    };
    let e = render(&ff, &job, &|_| {}, &CancellationToken::new()).await.unwrap_err();
    assert!(matches!(e, Error::Failed(_)), "{e}");
    assert!(!tmp.path().join("short.mp4").exists() && !tmp.path().join("short.mp4.tmp").exists());

    clip(tmp.path());
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(render(&ff, &job, &|_| {}, &cancel).await, Err(Error::Cancelled)));
    assert!(!tmp.path().join("short.mp4").exists());
    assert!(matches!(Ffmpeg::locate(Some(Path::new("/no/such/ffmpeg"))).await, Err(Error::NotFound)));
}
