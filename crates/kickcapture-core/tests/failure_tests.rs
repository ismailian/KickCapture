//! Transport and storage failures: connection resets, truncated bodies,
//! stalled responses, bogus payloads, broken playlists and disk errors.
//! Every scenario must end either complete and byte-exact, or with an
//! honest failure that `recover` can resume from.

mod common;

use std::{path::Path, sync::Arc, time::Duration};

use common::{Live, NetFault, TEST_TIMEOUT, serve, test_settings};
use kickcapture_core::{
    config::Settings,
    downloader::{DownloadRequest, MediaKind, SegmentDownloader, retry::RetryPolicy},
    http::{HeaderMap, HttpClient},
    monitor::Metrics,
    recorder::{EndReason, RecordOptions, Recorder, RecordingReport, RecordingStatus},
    recovery,
    resolver::resolver_for_input,
};
use tokio_util::sync::CancellationToken;

fn recorder(settings: &Settings, url: &str, metrics: Arc<Metrics>) -> Recorder {
    let http = HttpClient::new(&settings.network).unwrap();
    let resolver = resolver_for_input(url, http.clone()).unwrap();
    Recorder::new(settings.clone(), http, resolver, metrics)
}

fn options(out: &Path) -> RecordOptions {
    RecordOptions {
        quality: "best".into(),
        output_dir: out.to_path_buf(),
        max_duration: None,
        max_size: None,
        assemble: true,
        continue_after: None,
    }
}

async fn record(settings: &Settings, url: &str, out: &Path) -> (RecordingReport, Arc<Metrics>) {
    let metrics = Arc::new(Metrics::new());
    let rec = recorder(settings, url, Arc::clone(&metrics));
    let report = tokio::time::timeout(TEST_TIMEOUT, rec.record(options(out), CancellationToken::new()))
        .await
        .expect("recording timed out")
        .expect("recording failed");
    (report, metrics)
}

fn output(report: &RecordingReport) -> Vec<u8> {
    std::fs::read(report.dir.join("recording.ts")).unwrap()
}

/// No `.part` files may survive a finished recording.
fn assert_no_temp_files(dir: &Path) {
    for entry in std::fs::read_dir(dir.join("segments")).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(!name.to_string_lossy().ends_with(".part"), "leftover temp file {name:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resets_truncation_and_bogus_bodies_are_retried() {
    let live = Arc::new(Live::new(150, 20, 12));
    live.net_fault("/seg1002.ts", &[NetFault::Reset, NetFault::Reset]);
    live.net_fault("/seg1004.ts", &[NetFault::Truncate]);
    live.net_fault("/seg1006.ts", &[NetFault::Html]);
    live.net_fault("/seg1008.ts", &[NetFault::Truncate, NetFault::Reset, NetFault::Html]);
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());

    let (report, metrics) = record(&settings, &format!("http://{addr}/master.m3u8"), tmp.path()).await;

    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.missing, 0);
    assert_eq!(output(&report), live.expected_recording(1000..1012));
    assert_eq!(live.segment_hits(1002), 3);
    assert_eq!(live.segment_hits(1004), 2);
    assert_eq!(live.segment_hits(1006), 2);
    assert_eq!(live.segment_hits(1008), 4);
    assert!(metrics.snapshot().retries >= 7);
    assert_no_temp_files(&report.dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_segment_times_out_and_is_retried() {
    let live = Arc::new(Live::new(200, 30, 10));
    live.net_fault("/seg1003.ts", &[NetFault::Stall(Duration::from_millis(2500))]);
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = test_settings(tmp.path());
    settings.network.request_timeout_seconds = 1;

    let (report, _) = record(&settings, &format!("http://{addr}/master.m3u8"), tmp.path()).await;

    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.missing, 0);
    assert_eq!(live.segment_hits(1003), 2, "the stalled request is abandoned and retried once");
    assert_eq!(output(&report), live.expected_recording(1000..1010));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn flaky_playlist_endpoint_does_not_lose_segments() {
    // The sliding window outlives the outage, so nothing may be lost.
    let live = Arc::new(Live::new(200, 40, 16));
    live.net_fault(
        "/media.m3u8",
        &[
            // While connecting (within its retry budget)...
            NetFault::Reset,
            NetFault::Garbage,
            NetFault::Pass,
            // ...and repeatedly while recording.
            NetFault::Pass,
            NetFault::Html,
            NetFault::Truncate,
            NetFault::Pass,
            NetFault::Stall(Duration::from_millis(1500)),
            NetFault::Garbage,
            NetFault::Reset,
        ],
    );
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = test_settings(tmp.path());
    settings.network.request_timeout_seconds = 1;

    let (report, _) = record(&settings, &format!("http://{addr}/master.m3u8"), tmp.path()).await;

    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.missing, 0);
    assert_eq!(output(&report), live.expected_recording(1000..1016));
    for seq in 1000..1016 {
        assert_eq!(live.segment_hits(seq), 1, "segment {seq}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disk_error_is_not_retried_as_a_network_error() {
    let live = Arc::new(Live::new(100, 10, 5));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());
    let metrics = Arc::new(Metrics::new());
    let http = HttpClient::new(&settings.network).unwrap();
    let policy = RetryPolicy {
        max_retries: 5,
        initial_delay: Duration::from_millis(10),
        max_delay: Duration::from_millis(50),
        jitter: false,
    };
    let dl = SegmentDownloader::new(http, HeaderMap::new(), policy, 1 << 20, false, Arc::clone(&metrics));
    let req = DownloadRequest {
        url: format!("http://{addr}/seg1001.ts").parse().unwrap(),
        byte_range: None,
        dest: tmp.path().join("no-such-dir").join("E00-000000001001.ts"),
        kind: MediaKind::MpegTs,
    };

    let err = dl.download(&req, &CancellationToken::new()).await.unwrap_err();

    assert!(matches!(err, kickcapture_core::Error::Io { .. }), "{err}");
    assert_eq!(live.segment_hits(1001), 1, "a disk error must not trigger network retries");
    assert_eq!(metrics.snapshot().disk_write_failures, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disk_failure_mid_recording_fails_honestly_and_resumes() {
    // Downloads are serial and segment 1004 stalls before its response, so
    // the segment directory can be swapped out with no file open in it.
    let live = Arc::new(Live::new(150, 100, 12));
    live.net_fault("/seg1004.ts", &[NetFault::Stall(Duration::from_millis(2500))]);
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = test_settings(tmp.path());
    settings.recording.segment_concurrency = 1;
    let url = format!("http://{addr}/master.m3u8");

    let metrics = Arc::new(Metrics::new());
    let rec = recorder(&settings, &url, Arc::clone(&metrics));
    let out = tmp.path().to_path_buf();
    let task = tokio::spawn(async move { rec.record(options(&out), CancellationToken::new()).await });
    let tmp_path = recording_dir_at_1003(&live, tmp.path()).await;
    let segs = tmp_path.join("segments");
    let moved = tmp_path.join("segments.moved");
    // Windows may briefly hold a just-written file open (indexer, antivirus).
    let mut tries = 0;
    while let Err(e) = std::fs::rename(&segs, &moved) {
        tries += 1;
        assert!(tries < 50, "could not move the segment directory: {e}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::write(&segs, b"not a directory").unwrap();

    let report = tokio::time::timeout(TEST_TIMEOUT, task).await.unwrap().unwrap().unwrap();

    assert!(matches!(report.end_reason, EndReason::Fatal(_)), "{:?}", report.end_reason);
    assert_ne!(report.status, RecordingStatus::Completed);
    assert!(metrics.snapshot().disk_write_failures >= 1);

    // Disk "repaired": the recording resumes and completes byte-exact.
    std::fs::remove_file(&segs).unwrap();
    std::fs::rename(&moved, &segs).unwrap();
    let session = recovery::load_session(&tmp_path, true).unwrap();
    assert!(session.report.segments_invalid.is_empty());
    let rec = recorder(&settings, &url, Arc::new(Metrics::new()));
    let report = tokio::time::timeout(TEST_TIMEOUT, rec.resume(session, options(&settings.general.output_directory), CancellationToken::new()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.missing, 0, "segment 1004 is still listed and must be retried");
    assert_eq!(output(&report), live.expected_recording(1000..1012));
}

/// Waits until the recording directory exists and segment 1003 is stored,
/// then returns the directory.
async fn recording_dir_at_1003(live: &Live, out: &Path) -> std::path::PathBuf {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        assert!(tokio::time::Instant::now() < deadline, "recording never reached segment 1003");
        if live.segment_hits(1004) > 0
            && let Some(dir) = std::fs::read_dir(out.join("127_0_0_1"))
                .ok()
                .and_then(|mut d| d.next())
                .and_then(|e| e.ok())
                .map(|e| e.path())
            && dir.join("segments").join("E00-000000001003.ts").is_file()
        {
            return dir;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
