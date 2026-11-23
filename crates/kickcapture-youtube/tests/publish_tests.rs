//! End-to-end publishing against a fake Google: sign-in with PKCE, chunked
//! resumable uploads, and every failure the upload must survive.

mod mock_google;

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use chrono::Utc;
use kickcapture_core::{
    config::Privacy,
    downloader::retry::RetryPolicy,
    recorder::RecordingStatus,
    storage::{Manifest, OutputRecord},
};
use kickcapture_youtube::{
    Error, OAuthClient, PublishItem, PublishOptions, Publisher, TokenStore,
    metadata::TemplateValues,
    oauth::{Credentials, LoginOptions},
    publish::{Progress, STATE_FILE},
    token::StoredToken,
    upload::UploadConfig,
};
use mock_google::{Fault, MockGoogle};
use tokio_util::sync::CancellationToken;

const CHUNK: u64 = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);

fn client(g: &MockGoogle) -> OAuthClient {
    OAuthClient::new("test-client".into(), "test-secret".into(), g.endpoints(), Duration::from_secs(5)).unwrap()
}

/// A signed-in token store whose access token the mock accepts.
fn signed_in(dir: &Path, refresh_token: &str) -> TokenStore {
    let store = TokenStore::in_dir(dir);
    store
        .save(&StoredToken {
            client_id: "test-client".into(),
            refresh_token: refresh_token.into(),
            access_token: Some("at-initial".into()),
            expires_at: Some(Utc::now() + chrono::Duration::hours(1)),
            scope: kickcapture_youtube::UPLOAD_SCOPE.into(),
            created_at: Utc::now(),
        })
        .unwrap();
    store
}

fn publisher(g: &MockGoogle, config_dir: &Path) -> Publisher {
    let store = signed_in(config_dir, "rt-1");
    Publisher::new(Credentials::load(client(g), store).unwrap())
}

fn options() -> PublishOptions {
    PublishOptions {
        privacy: Privacy::Unlisted,
        title_template: "{channel} - {title} ({date})".into(),
        description_template: "Recorded from {channel}.\nCategory: {category}".into(),
        tags: vec!["kick".into(), "xqc".into()],
        category_id: "20".into(),
        made_for_kids: false,
        publish_at: None,
        allow_incomplete: false,
        force: false,
        upload: UploadConfig {
            chunk_size: CHUNK,
            notify_subscribers: false,
            retry: RetryPolicy {
                max_retries: 6,
                initial_delay: Duration::from_millis(10),
                max_delay: Duration::from_millis(50),
                jitter: false,
            },
        },
    }
}

/// A finished recording with one output of `len` pseudo-random bytes.
fn recording(dir: &Path, len: usize, status: RecordingStatus) -> Vec<u8> {
    let mut rng = fastrand::Rng::with_seed(len as u64);
    let data: Vec<u8> = (0..len).map(|_| rng.u8(..)).collect();
    std::fs::write(dir.join("recording.ts"), &data).unwrap();
    let mut m = Manifest::default();
    m.channel = "xqc".into();
    m.recording_id = "rec".into();
    m.title = Some("Late night <stream>".into());
    m.category = Some("Just Chatting".into());
    m.started_at = Some("2026-11-20T18:30:00Z".parse().unwrap());
    m.status = status;
    m.outputs = vec![OutputRecord { filename: "recording.ts".into(), size: len as u64, segments: 10, verified: true }];
    m.save(&dir.join("manifest.json")).unwrap();
    data
}

async fn publish(p: &Publisher, dir: &Path, opts: &PublishOptions) -> kickcapture_youtube::Result<Vec<kickcapture_youtube::PublishedVideo>> {
    let noop = |_: Progress<'_>| {};
    let item = Publisher::plan_recording(dir, opts)?;
    tokio::time::timeout(TIMEOUT, p.publish(&item, opts, &noop, &CancellationToken::new())).await.expect("publish timed out")
}

#[tokio::test]
async fn login_exchanges_the_code_with_pkce_and_refreshes() {
    let g = MockGoogle::start().await;
    let c = client(&g);
    let state = Arc::clone(&g.state);
    let token = c
        .login(
            LoginOptions { port: 0, timeout: Duration::from_secs(10) },
            |url| {
                // The "browser": consent, then the redirect back to us.
                let q: std::collections::HashMap<String, String> = url.query_pairs().into_owned().collect();
                state.lock().unwrap().challenge = Some(q["code_challenge"].clone());
                let back = format!("{}/?state={}&code=good-code&scope=x", q["redirect_uri"], q["state"]);
                tokio::spawn(async move {
                    reqwest::get(back).await.unwrap();
                });
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(token.refresh_token, "rt-1");
    assert_eq!(token.client_id, "test-client");
    assert!(token.fresh_access_token().is_some());

    let dir = tempfile::tempdir().unwrap();
    let store = TokenStore::in_dir(dir.path());
    store.save(&token).unwrap();
    let creds = Credentials::load(c, store.clone()).unwrap();
    let first = creds.access_token(false).await.unwrap();
    assert_eq!(g.s().refreshes, 0, "a fresh access token is reused");
    let second = creds.access_token(true).await.unwrap();
    assert_ne!(first, second);
    assert_eq!(g.s().refreshes, 1);
    assert_eq!(store.load().unwrap().unwrap().access_token.as_deref(), Some(second.as_str()), "refreshed token is saved");
}

#[tokio::test]
async fn wrong_pkce_verifier_is_rejected() {
    let g = MockGoogle::start().await;
    let state = Arc::clone(&g.state);
    let r = client(&g)
        .login(
            LoginOptions { port: 0, timeout: Duration::from_secs(10) },
            |url| {
                let q: std::collections::HashMap<String, String> = url.query_pairs().into_owned().collect();
                state.lock().unwrap().challenge = Some("not-the-challenge".into());
                let back = format!("{}/?state={}&code=good-code", q["redirect_uri"], q["state"]);
                tokio::spawn(async move {
                    reqwest::get(back).await.unwrap();
                });
            },
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(r, Err(Error::ReauthRequired(_))), "{r:?}");
}

#[tokio::test]
async fn publishes_in_chunks_with_metadata_and_only_once() {
    let g = MockGoogle::start().await;
    let cfg = tempfile::tempdir().unwrap();
    let rec = tempfile::tempdir().unwrap();
    let data = recording(rec.path(), (5 * CHUNK + 1234) as usize, RecordingStatus::Completed);
    let p = publisher(&g, cfg.path());

    let max_sent = AtomicU64::new(0);
    let progress = |pr: Progress<'_>| {
        assert!(pr.sent <= pr.total);
        max_sent.fetch_max(pr.sent, Ordering::Relaxed);
    };
    let item = Publisher::plan_recording(rec.path(), &options()).unwrap();
    let videos = p.publish(&item, &options(), &progress, &CancellationToken::new()).await.unwrap();

    assert_eq!(videos.len(), 1);
    assert_eq!(videos[0].url, "https://youtu.be/vid0");
    assert!(!videos[0].already_published);
    assert_eq!(max_sent.load(Ordering::Relaxed), data.len() as u64);
    {
        let s = g.s();
        assert_eq!(s.sessions.len(), 1);
        assert_eq!(s.sessions[0].data, data);
        assert_eq!(s.sessions[0].content_type, "video/mp2t");
        assert_eq!(s.chunk_puts, 6);
        let m = &s.metadata[0];
        assert_eq!(m["snippet"]["title"], "xqc - Late night stream (2026-11-20)");
        assert_eq!(m["snippet"]["description"], "Recorded from xqc.\nCategory: Just Chatting");
        assert_eq!(m["snippet"]["tags"], serde_json::json!(["kick", "xqc"]));
        assert_eq!(m["status"]["privacyStatus"], "unlisted");
        assert_eq!(m["recordingDetails"]["recordingDate"], "2026-11-20T18:30:00Z");
        assert!(s.query_strings[0].contains("notifySubscribers=false"));
    }
    // The upload state no longer holds a live session URI.
    let state = std::fs::read_to_string(rec.path().join(STATE_FILE)).unwrap();
    assert!(state.contains("vid0") && !state.contains("upload_id"), "{state}");

    let again = publish(&p, rec.path(), &options()).await.unwrap();
    assert!(again[0].already_published);
    assert_eq!(g.s().sessions.len(), 1, "a published file is not uploaded twice");

    let forced = publish(&p, rec.path(), &PublishOptions { force: true, ..options() }).await.unwrap();
    assert_eq!(forced[0].video_id, "vid1");
}

#[tokio::test]
async fn survives_resets_server_errors_and_token_expiry() {
    let g = MockGoogle::start().await;
    {
        let mut s = g.s();
        s.chunk_faults.insert(1, Fault::Reset);
        s.chunk_faults.insert(3, Fault::Status(503, "backendError"));
        s.chunk_faults.insert(4, Fault::RevokeAccess);
        s.chunk_faults.insert(6, Fault::Status(500, "internalError"));
        s.start_faults.push_back(Fault::Status(503, "backendError"));
    }
    let cfg = tempfile::tempdir().unwrap();
    let rec = tempfile::tempdir().unwrap();
    let data = recording(rec.path(), (6 * CHUNK + 99) as usize, RecordingStatus::Completed);
    let p = publisher(&g, cfg.path());

    let videos = publish(&p, rec.path(), &options()).await.unwrap();

    let s = g.s();
    assert_eq!(videos[0].video_id, "vid0");
    assert_eq!(s.sessions.len(), 1, "one session despite every interruption");
    assert_eq!(s.sessions[0].data, data, "byte-exact after resuming");
    assert_eq!(s.refreshes, 1, "the expired access token was refreshed once");
    assert!(s.status_queries >= 4, "each interruption asks the server where to resume");
}

#[tokio::test]
async fn an_expired_session_starts_over() {
    let g = MockGoogle::start().await;
    g.s().chunk_faults.insert(2, Fault::Expire);
    let cfg = tempfile::tempdir().unwrap();
    let rec = tempfile::tempdir().unwrap();
    let data = recording(rec.path(), (4 * CHUNK) as usize, RecordingStatus::Completed);
    let p = publisher(&g, cfg.path());

    let videos = publish(&p, rec.path(), &options()).await.unwrap();

    let s = g.s();
    assert_eq!(s.sessions.len(), 2);
    assert_eq!(videos[0].video_id, "vid1");
    assert_eq!(s.sessions[1].data, data);
}

#[tokio::test]
async fn an_interrupted_publish_resumes_in_a_later_run() {
    let g = MockGoogle::start().await;
    // A permanent error stops the first run after two chunks.
    g.s().chunk_faults.insert(2, Fault::Status(400, "badRequest"));
    let cfg = tempfile::tempdir().unwrap();
    let rec = tempfile::tempdir().unwrap();
    let data = recording(rec.path(), (5 * CHUNK + 7) as usize, RecordingStatus::Completed);
    let p = publisher(&g, cfg.path());

    let err = publish(&p, rec.path(), &options()).await.unwrap_err();
    assert!(matches!(err, Error::Api { status: 400, .. }), "{err}");
    assert_eq!(g.s().sessions[0].data.len() as u64, 2 * CHUNK);
    let state = std::fs::read_to_string(rec.path().join(STATE_FILE)).unwrap();
    assert!(state.contains("upload_id"), "the session is kept for resuming");

    // A new process: fresh publisher, same recording.
    let p = publisher(&g, cfg.path());
    let videos = publish(&p, rec.path(), &options()).await.unwrap();

    let s = g.s();
    assert_eq!(s.sessions.len(), 1, "resumed the stored session instead of starting over");
    assert_eq!(videos[0].video_id, "vid0");
    assert_eq!(s.sessions[0].data, data);
    // 6 chunks: 2 stored + 1 refused in the first run, the remaining 4 now.
    assert_eq!(s.chunk_puts, 3 + 4, "only the remaining chunks were sent");
}

#[tokio::test]
async fn a_changed_file_never_continues_an_old_session() {
    let g = MockGoogle::start().await;
    g.s().chunk_faults.insert(1, Fault::Status(400, "badRequest"));
    let cfg = tempfile::tempdir().unwrap();
    let rec = tempfile::tempdir().unwrap();
    recording(rec.path(), (3 * CHUNK) as usize, RecordingStatus::Completed);
    let p = publisher(&g, cfg.path());
    publish(&p, rec.path(), &options()).await.unwrap_err();

    // The output is rebuilt (e.g. by `recover`) with different content.
    let data = recording(rec.path(), (3 * CHUNK + 5) as usize, RecordingStatus::Completed);
    let videos = publish(&p, rec.path(), &options()).await.unwrap();

    let s = g.s();
    assert_eq!(s.sessions.len(), 2);
    assert_eq!(videos[0].video_id, "vid1");
    assert_eq!(s.sessions[1].data, data);
}

#[tokio::test]
async fn quota_errors_are_not_retried() {
    let g = MockGoogle::start().await;
    g.s().start_faults.push_back(Fault::Status(403, "quotaExceeded"));
    let cfg = tempfile::tempdir().unwrap();
    let rec = tempfile::tempdir().unwrap();
    recording(rec.path(), CHUNK as usize, RecordingStatus::Completed);
    let p = publisher(&g, cfg.path());

    let err = publish(&p, rec.path(), &options()).await.unwrap_err();

    match &err {
        Error::Api { status: 403, reason, message, .. } => {
            assert_eq!(reason.as_deref(), Some("quotaExceeded"));
            assert!(message.contains("quota"), "{message}");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(g.s().sessions.is_empty());
}

#[tokio::test]
async fn a_revoked_sign_in_asks_for_login_again() {
    let g = MockGoogle::start().await;
    g.s().revoked_refresh.insert("rt-dead".into());
    g.s().valid_access.clear();
    let cfg = tempfile::tempdir().unwrap();
    let rec = tempfile::tempdir().unwrap();
    recording(rec.path(), CHUNK as usize, RecordingStatus::Completed);
    let store = signed_in(cfg.path(), "rt-dead");
    let p = Publisher::new(Credentials::load(client(&g), store).unwrap());

    let err = publish(&p, rec.path(), &options()).await.unwrap_err();

    assert!(matches!(err, Error::ReauthRequired(_)), "{err}");
}

#[tokio::test]
async fn unfinished_or_incomplete_recordings_are_refused() {
    let rec = tempfile::tempdir().unwrap();
    assert!(matches!(Publisher::plan_recording(rec.path(), &options()), Err(Error::Recording(_))), "not a recording");

    recording(rec.path(), 1000, RecordingStatus::Recording);
    let err = Publisher::plan_recording(rec.path(), &options()).unwrap_err();
    assert!(err.to_string().contains("not finished"), "{err}");

    recording(rec.path(), 1000, RecordingStatus::Interrupted);
    let err = Publisher::plan_recording(rec.path(), &options()).unwrap_err();
    assert!(err.to_string().contains("incomplete"), "{err}");
    let allowed = PublishOptions { allow_incomplete: true, ..options() };
    assert_eq!(Publisher::plan_recording(rec.path(), &allowed).unwrap().files, ["recording.ts"]);

    // Output names from the manifest must stay inside the directory.
    let mut m = Manifest::load(&rec.path().join("manifest.json")).unwrap();
    m.status = RecordingStatus::Completed;
    m.outputs[0].filename = "../../etc/passwd".into();
    m.save(&rec.path().join("manifest.json")).unwrap();
    assert!(Publisher::plan_recording(rec.path(), &options()).is_err());
}

#[tokio::test]
async fn a_stored_session_for_another_host_is_never_used() {
    // `youtube.json` is a file on disk: if it is edited to point the session
    // elsewhere, the bearer token must not follow it.
    let g = MockGoogle::start().await;
    let elsewhere = MockGoogle::start().await;
    g.s().chunk_faults.insert(1, Fault::Status(400, "badRequest"));
    let cfg = tempfile::tempdir().unwrap();
    let rec = tempfile::tempdir().unwrap();
    let data = recording(rec.path(), (3 * CHUNK) as usize, RecordingStatus::Completed);
    let p = publisher(&g, cfg.path());
    publish(&p, rec.path(), &options()).await.unwrap_err();

    let state_path = rec.path().join(STATE_FILE);
    let state = std::fs::read_to_string(&state_path).unwrap();
    assert!(state.contains(&g.addr.to_string()));
    std::fs::write(&state_path, state.replace(&g.addr.to_string(), &elsewhere.addr.to_string())).unwrap();

    let videos = publish(&p, rec.path(), &options()).await.unwrap();

    {
        let e = elsewhere.s();
        assert_eq!(e.chunk_puts + e.status_queries, 0, "nothing was sent to the other host");
    }
    let s = g.s();
    assert_eq!(s.sessions.len(), 2, "a fresh session was started instead");
    assert_eq!(videos[0].video_id, "vid1");
    assert_eq!(s.sessions[1].data, data);
}

#[tokio::test]
async fn a_clip_is_published_with_its_own_title() {
    let g = MockGoogle::start().await;
    let cfg = tempfile::tempdir().unwrap();
    let clip = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..CHUNK as usize + 10).map(|i| (i % 251) as u8).collect();
    std::fs::write(clip.path().join("clip.ts"), &data).unwrap();
    let values = TemplateValues {
        channel: "xqc".into(),
        title: "Late night".into(),
        category: "Just Chatting".into(),
        date: "2026-11-20".into(),
        time: "18:30".into(),
        clip: "03".into(),
        ..TemplateValues::default()
    };
    let item = PublishItem::single(clip.path(), "clip.ts", values, None).unwrap();
    let opts = PublishOptions { title_template: "{channel}: {title} #{clip}".into(), ..options() };
    let p = publisher(&g, cfg.path());
    let noop = |_: Progress<'_>| {};

    let videos = p.publish(&item, &opts, &noop, &CancellationToken::new()).await.unwrap();

    assert_eq!(videos[0].file, "clip.ts");
    let s = g.s();
    assert_eq!(s.sessions[0].data, data);
    assert_eq!(s.metadata[0]["snippet"]["title"], "xqc: Late night #03");
    assert!(s.metadata[0].get("recordingDetails").is_none());
    assert!(clip.path().join(STATE_FILE).is_file(), "the clip keeps its own upload state");
    assert!(PublishItem::single(clip.path(), "../clip.ts", TemplateValues::default(), None).is_err());
}
