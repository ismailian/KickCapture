//! End-to-end tests against a simulated live HLS origin.

mod common;

use std::{
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use common::{Live, TEST_TIMEOUT, serve, test_settings};
use kickcapture_core::{
    config::Settings,
    http::HttpClient,
    monitor::Metrics,
    recorder::{EndReason, RecordOptions, Recorder, RecordingReport, RecordingStatus},
    recovery,
    resolver::resolver_for_input,
    storage::RecordingLayout,
};
use tokio_util::sync::CancellationToken;

fn recorder(settings: &Settings, url: &str) -> Recorder {
    let http = HttpClient::new(&settings.network).unwrap();
    let resolver = resolver_for_input(url, http.clone()).unwrap();
    Recorder::new(settings.clone(), http, resolver, Arc::new(Metrics::new()))
}

fn options(out: &Path, quality: &str) -> RecordOptions {
    RecordOptions {
        quality: quality.into(),
        output_dir: out.to_path_buf(),
        max_duration: None,
        max_size: None,
        assemble: true,
        continue_after: None,
    }
}

async fn record(settings: &Settings, url: &str, opts: RecordOptions) -> RecordingReport {
    let rec = recorder(settings, url);
    tokio::time::timeout(TEST_TIMEOUT, rec.record(opts, CancellationToken::new()))
        .await
        .expect("recording timed out")
        .expect("recording failed")
}

fn output(report: &RecordingReport) -> Vec<u8> {
    std::fs::read(report.dir.join("recording.ts")).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_live_stream_end_to_end() {
    let live = Arc::new(Live::new(150, 5, 14));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());
    let url = format!("http://{addr}/master.m3u8");

    let report = record(&settings, &url, options(tmp.path(), "best")).await;

    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.end_reason, EndReason::StreamEnded);
    assert_eq!(report.segments, 14);
    assert_eq!(report.missing, 0);
    assert_eq!(output(&report), live.expected_recording(1000..1014));
    // Exactly one request per segment: no duplicate downloads.
    for seq in 1000..1014 {
        assert_eq!(live.segment_hits(seq), 1, "segment {seq}");
    }
    // Best quality chosen, not the 360p variant.
    assert_eq!(live.hits("/low.m3u8"), 0);
    assert!(live.hits("/media.m3u8") > 1, "playlist must be refreshed");

    // Manifest + metadata are present and consistent.
    let manifest = kickcapture_core::storage::Manifest::load(&report.dir.join("manifest.json")).unwrap();
    assert_eq!(manifest.status, RecordingStatus::Completed);
    assert_eq!(manifest.segments.len(), 14);
    assert_eq!(manifest.quality.unwrap().name, "720p60");
    assert!(report.dir.join("metadata.json").is_file());
    assert!(report.outputs[0].verified);
    // Directory layout: recordings/<channel>/<timestamp>
    assert_eq!(report.dir.parent().unwrap().file_name().unwrap(), "127_0_0_1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transient_errors_are_retried() {
    let live = Arc::new(Live::new(150, 6, 10));
    live.faults.lock().unwrap().insert(1003, vec![500, 503]);
    live.faults.lock().unwrap().insert(1005, vec![429]);
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());

    let report = record(&settings, &format!("http://{addr}/master.m3u8"), options(tmp.path(), "720p60")).await;

    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.missing, 0);
    assert_eq!(live.segment_hits(1003), 3);
    assert_eq!(live.segment_hits(1005), 2);
    assert_eq!(output(&report), live.expected_recording(1000..1010));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unrecoverable_segment_is_reported_not_hidden() {
    let live = Arc::new(Live::new(200, 6, 12));
    live.gone.lock().unwrap().push(1004);
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());

    let report = record(&settings, &format!("http://{addr}/master.m3u8"), options(tmp.path(), "best")).await;

    assert_eq!(report.status, RecordingStatus::Interrupted, "gaps must not be reported as complete");
    assert_eq!(report.missing, 1);
    assert_eq!(report.gaps, vec![(0, 1004, 1004)]);
    let expected: Vec<u64> = (1000..1012).filter(|s| *s != 1004).collect();
    assert_eq!(output(&report), live.expected_recording(expected));
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(report.dir.join("metadata.json")).unwrap()).unwrap();
    assert_eq!(meta["complete"], false);
    assert_eq!(meta["missing_count"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unavailable_quality_is_an_error_not_a_downgrade() {
    let live = Arc::new(Live::new(200, 6, 12));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());
    let rec = recorder(&settings, &format!("http://{addr}/master.m3u8"));
    let err = rec.record(options(tmp.path(), "1080p60"), CancellationToken::new()).await.unwrap_err();
    assert!(matches!(err, kickcapture_core::Error::NoAvailableQuality { .. }), "{err}");
    // Explicit fallback list is honoured.
    let report = record(&settings, &format!("http://{addr}/master.m3u8"), options(tmp.path(), "1080p60,360p")).await;
    assert_eq!(report.status, RecordingStatus::Completed);
    assert!(live.hits("/low.m3u8") > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_then_recover_without_redownloading() {
    // Window covers the whole stream so nothing expires during the "crash".
    let live = Arc::new(Live::new(250, 100, 16));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());
    let url = format!("http://{addr}/master.m3u8");

    // Run, then kill the recording abruptly (future dropped: no finalize).
    let rec = recorder(&settings, &url);
    let crashed = tokio::time::timeout(Duration::from_millis(900), rec.record(options(tmp.path(), "best"), CancellationToken::new())).await;
    assert!(crashed.is_err(), "recording should still have been running");
    drop(rec);

    let channel_dir = tmp.path().join("127_0_0_1");
    let dir = std::fs::read_dir(&channel_dir).unwrap().next().unwrap().unwrap().path();
    let before: Vec<u64> = (1000..1016).filter(|s| live.segment_hits(*s) > 0).collect();
    assert!(before.len() >= 3, "some segments should have been captured: {before:?}");
    // Leave a torn temp file as a crash artefact.
    std::fs::write(dir.join("segments").join("E00-000000009999.ts.part"), b"partial").unwrap();

    let session = tokio::task::spawn_blocking({
        let dir = dir.clone();
        move || recovery::load_session(&dir, true)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(session.report.temp_files_removed >= 1);
    assert!(session.report.segments_invalid.is_empty());
    let recorded_before = session.manifest.segments.len() as u64 + session.report.segments_adopted;
    assert!(recorded_before >= 1);

    let rec = recorder(&settings, &url);
    let mut opts = options(tmp.path(), "best");
    opts.quality = session.manifest.quality.clone().unwrap().name;
    let report = tokio::time::timeout(TEST_TIMEOUT, rec.resume(session, opts, CancellationToken::new()))
        .await
        .unwrap()
        .unwrap();

    assert_eq!(report.dir, dir);
    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.segments, 16);
    assert_eq!(output(&report), live.expected_recording(1000..1016));
    // Segments that were fully stored before the crash were not fetched again.
    for seq in 1000..1016 {
        assert!(live.segment_hits(seq) <= 2, "segment {seq} fetched {} times", live.segment_hits(seq));
    }
    let manifest = kickcapture_core::storage::Manifest::load(&dir.join("manifest.json")).unwrap();
    assert_eq!(manifest.sessions, 2);
    assert!(!dir.join("segments").join("E00-000000009999.ts.part").exists());
    assert!(RecordingLayout::open(&dir).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumed_segments_are_never_refetched() {
    // Stricter variant: record part of a stream cleanly (user stop), then
    // resume; every segment must be requested exactly once overall.
    let live = Arc::new(Live::new(250, 100, 14));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());
    let url = format!("http://{addr}/master.m3u8");

    let rec = recorder(&settings, &url);
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        c2.cancel();
    });
    let first = tokio::time::timeout(TEST_TIMEOUT, rec.record(options(tmp.path(), "best"), cancel)).await.unwrap().unwrap();
    assert_eq!(first.end_reason, EndReason::UserStop);
    assert!(first.segments >= 3 && first.segments < 14, "{first:?}");

    let session = recovery::load_session(&first.dir, true).unwrap();
    let rec = recorder(&settings, &url);
    let report = rec.resume(session, options(tmp.path(), "720p60"), CancellationToken::new()).await.unwrap();
    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.segments, 14);
    for seq in 1000..1014 {
        assert_eq!(live.segment_hits(seq), 1, "segment {seq}");
    }
    assert_eq!(output(&report), live.expected_recording(1000..1014));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_latency_prefetch_is_reconciled_without_duplicates() {
    let mut l = Live::new(200, 6, 12);
    l.prefetch = 2;
    let live = Arc::new(l);
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = test_settings(tmp.path());
    settings.recording.low_latency = true;

    let report = record(&settings, &format!("http://{addr}/master.m3u8"), options(tmp.path(), "best")).await;

    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.segments, 12);
    assert_eq!(output(&report), live.expected_recording(1000..1012));
    for seq in 1000..1012 {
        assert_eq!(live.segment_hits(seq), 1, "segment {seq} downloaded more than once");
    }
    // No unconfirmed prefetch payloads left behind.
    let leftovers = std::fs::read_dir(report.dir.join("segments"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("prefetch-"))
        .count();
    assert_eq!(leftovers, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_playlist_url_is_reresolved() {
    let live = Arc::new(Live::new(200, 6, 14));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());
    let l2 = Arc::clone(&live);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(700)).await;
        l2.generation.fetch_add(1, Ordering::SeqCst); // old media URL now returns 403
    });

    let report = record(&settings, &format!("http://{addr}/master.m3u8"), options(tmp.path(), "best")).await;

    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.segments, 14);
    assert!(live.hits("/master.m3u8") >= 2, "master should be re-resolved after 403");
    assert_eq!(output(&report), live.expected_recording(1000..1014));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duration_limit_stops_cleanly() {
    let live = Arc::new(Live::new(150, 6, 40));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());
    let mut opts = options(tmp.path(), "best");
    opts.max_duration = Some(Duration::from_millis(1200)); // 8 segments of 0.15 s

    let report = record(&settings, &format!("http://{addr}/master.m3u8"), opts).await;

    assert_eq!(report.end_reason, EndReason::DurationLimit);
    assert_eq!(report.status, RecordingStatus::Completed);
    assert_eq!(report.segments, 8, "{report:?}");
    assert_eq!(output(&report), live.expected_recording(1000..1008));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_edge_starts_near_live_without_reporting_gaps() {
    // 20-segment window from the start: the backlog is large.
    let live = Arc::new(Live::new(150, 20, 12));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = test_settings(tmp.path());
    settings.recording.live_edge = Some(1);

    let report = record(&settings, &format!("http://{addr}/master.m3u8"), options(tmp.path(), "best")).await;

    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(report.missing, 0);
    // The first playlist offered 1000..=1002; only the newest one is captured.
    assert_eq!(live.segment_hits(1000), 0);
    assert_eq!(live.segment_hits(1001), 0);
    assert_eq!(report.segments, 10);
    assert_eq!(output(&report), live.expected_recording(1002..1012));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refuses_to_start_without_enough_disk_space() {
    let live = Arc::new(Live::new(150, 6, 6));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = test_settings(tmp.path());
    settings.storage.min_free_space = "1000000TB".into();
    let rec = recorder(&settings, &format!("http://{addr}/master.m3u8"));
    let err = rec.record(options(tmp.path(), "best"), CancellationToken::new()).await.unwrap_err();
    assert!(matches!(err, kickcapture_core::Error::DiskSpace(_)), "{err}");
    assert_eq!(live.hits("/master.m3u8"), 0, "nothing should be requested");
    assert!(std::fs::read_dir(tmp.path()).unwrap().next().is_none(), "no directory should be created");
}

fn segment_files(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("segments")).map(|r| r.count()).unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_assembly_builds_output_while_recording() {
    let live = Arc::new(Live::new(150, 6, 12));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());

    let report = record(&settings, &format!("http://{addr}/master.m3u8"), options(tmp.path(), "best")).await;

    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    let manifest = kickcapture_core::storage::Manifest::load(&report.dir.join("manifest.json")).unwrap();
    let lo = manifest.live_output.expect("output should have been assembled live");
    assert_eq!(lo.segments, 12);
    assert_eq!(lo.end, std::fs::metadata(report.dir.join("recording.ts")).unwrap().len());
    assert_eq!(output(&report), live.expected_recording(1000..1012));
    assert!(report.outputs[0].verified);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_segments_frees_space_as_it_goes() {
    let live = Arc::new(Live::new(150, 6, 12));
    live.faults.lock().unwrap().insert(1004, vec![503, 503]); // out-of-order completion
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = test_settings(tmp.path());
    settings.storage.preserve_segments = false;

    let report = record(&settings, &format!("http://{addr}/master.m3u8"), options(tmp.path(), "best")).await;

    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(output(&report), live.expected_recording(1000..1012));
    assert!(!report.dir.join("segments").exists(), "segment files should be gone");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_with_live_output_and_deleted_segments_recovers() {
    let live = Arc::new(Live::new(250, 100, 16));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = test_settings(tmp.path());
    settings.storage.preserve_segments = false;
    let url = format!("http://{addr}/master.m3u8");

    let rec = recorder(&settings, &url);
    let crashed =
        tokio::time::timeout(Duration::from_millis(1200), rec.record(options(tmp.path(), "best"), CancellationToken::new()))
            .await;
    assert!(crashed.is_err());
    drop(rec);
    let dir = std::fs::read_dir(tmp.path().join("127_0_0_1")).unwrap().next().unwrap().unwrap().path();
    // Simulate a torn append: garbage after the journaled end.
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(dir.join("recording.ts")).unwrap();
        f.write_all(&[0x47, 1, 2, 3]).unwrap();
    }

    let session = recovery::load_session(&dir, true).unwrap();
    assert!(session.report.segments_invalid.is_empty(), "{:?}", session.report.segments_invalid);
    let appended = session.manifest.live_output.as_ref().map_or(0, |l| l.segments);
    assert!(appended >= 1, "some segments should already be in recording.ts");

    let rec = recorder(&settings, &url);
    let report = rec.resume(session, options(tmp.path(), "720p60"), CancellationToken::new()).await.unwrap();
    assert_eq!(report.status, RecordingStatus::Completed, "{report:?}");
    assert_eq!(output(&report), live.expected_recording(1000..1016));
    assert_eq!(segment_files(&dir), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn back_to_back_files_continue_without_overlap_or_gap() {
    let live = Arc::new(Live::new(150, 100, 20));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let settings = test_settings(tmp.path());
    let url = format!("http://{addr}/master.m3u8");

    let mut first_opts = options(tmp.path(), "best");
    first_opts.max_duration = Some(Duration::from_millis(900)); // 6 segments
    let first = record(&settings, &url, first_opts).await;
    assert_eq!(first.end_reason, EndReason::DurationLimit);
    let cont = first.continuation.clone().expect("continuation");
    assert_eq!(cont.sequence, 1005);

    let mut second_opts = options(tmp.path(), "best");
    second_opts.continue_after = Some(cont);
    let second = record(&settings, &url, second_opts).await;

    assert_eq!(second.status, RecordingStatus::Completed, "{second:?}");
    assert_eq!(second.missing, 0);
    assert_eq!(output(&first), live.expected_recording(1000..1006));
    assert_eq!(output(&second), live.expected_recording(1006..1020));
    for seq in 1000..1020 {
        assert_eq!(live.segment_hits(seq), 1, "segment {seq}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preview_tap_gets_every_segment_in_order_without_extra_requests() {
    let live = Arc::new(Live::new(150, 5, 10));
    let addr = serve(Arc::clone(&live)).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = test_settings(tmp.path());
    settings.storage.preserve_segments = false;
    let url = format!("http://{addr}/master.m3u8");
    let rec = recorder(&settings, &url);
    let mut tap = rec.subscribe_segments();
    let collect = tokio::spawn(async move {
        let mut got = Vec::new();
        while let Ok(s) = tap.recv().await {
            got.push(s);
        }
        got
    });

    let report = tokio::time::timeout(TEST_TIMEOUT, rec.record(options(tmp.path(), "best"), CancellationToken::new()))
        .await
        .unwrap()
        .unwrap();
    drop(rec);
    let got = collect.await.unwrap();

    assert_eq!(report.segments, 10);
    let keys: Vec<u64> = got.iter().map(|s| s.key.1).collect();
    assert_eq!(keys, (1000..1010).collect::<Vec<_>>(), "in order, none missing");
    let joined: Vec<u8> = got.iter().flat_map(|s| s.data.iter().copied()).collect();
    assert_eq!(joined, output(&report), "the same bytes as the recording");
    for seq in 1000..1010 {
        assert_eq!(live.segment_hits(seq), 1, "no extra download for the preview");
    }
}
