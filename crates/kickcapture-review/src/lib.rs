//! The review page: a small web server on 127.0.0.1 that lists a
//! recording's clips with their video, transcript, the model's notes and the
//! signals, and saves your decision (keep / discard) and publishing texts to
//! each clip's `review.json`.
//!
//! Safety: it listens on the loopback interface only, every URL carries a
//! random token, the `Host` header must be the loopback address (no DNS
//! rebinding), and changes are JSON-only (a web page elsewhere cannot send
//! them without a CORS preflight, which this server never answers).

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations, rust_2018_idioms)]

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path as UrlPath, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use kickcapture_clips::{
    CLIP_FILE, ClipInfo,
    clips::list_clips,
    review::{Decision, Review},
    transcript::ClipTranscript,
};
use kickcapture_render::Ffmpeg;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::sync::CancellationToken;

pub const PREVIEW_FILE: &str = "preview.mp4";
/// Files the page may play, best first.
const MEDIA: &[&str] = &["short.mp4", "wide.mp4", PREVIEW_FILE];
const PAGE: &str = include_str!("page.html");

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0} has no clips yet; make them with `kickcapture clips`")]
    NoClips(String),
    #[error("cannot start the review page: {0}")]
    Bind(std::io::Error),
    #[error("{0}")]
    Clips(#[from] kickcapture_clips::Error),
}

#[derive(Debug)]
struct App {
    recording: PathBuf,
    host: String,
    ffmpeg: Option<Ffmpeg>,
    /// One preview made at a time.
    remux: tokio::sync::Mutex<()>,
}

/// A running review page.
#[derive(Debug)]
pub struct ReviewServer {
    pub url: String,
    pub addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl ReviewServer {
    /// Serves the clips of `recording` on 127.0.0.1:`port` (0 = any free
    /// port) until `stop` is cancelled. `ffmpeg` makes MP4 previews of clips
    /// that are not rendered yet.
    pub async fn start(recording: &Path, port: u16, ffmpeg: Option<Ffmpeg>, stop: CancellationToken) -> Result<Self, Error> {
        if list_clips(recording)?.is_empty() {
            return Err(Error::NoClips(recording.display().to_string()));
        }
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.map_err(Error::Bind)?;
        let addr = listener.local_addr().map_err(Error::Bind)?;
        let token = random_token();
        let app = Arc::new(App {
            recording: recording.to_path_buf(),
            host: addr.to_string(),
            ffmpeg,
            remux: tokio::sync::Mutex::new(()),
        });
        let routes = Router::new()
            .route("/api/clips", get(clips))
            .route("/api/clips/{id}", post(save))
            .route("/media/{id}/{file}", get(media));
        let router = Router::new()
            .route(&format!("/{token}/"), get(page))
            .nest(&format!("/{token}"), routes)
            .layer(middleware::from_fn_with_state(Arc::clone(&app), guard))
            .with_state(Arc::clone(&app));
        let task = tokio::spawn(async move {
            let shutdown = async move { stop.cancelled().await };
            if let Err(e) = axum::serve(listener, router).with_graceful_shutdown(shutdown).await {
                tracing::warn!(error = %e, "review page stopped");
            }
        });
        Ok(Self { url: format!("http://{addr}/{token}/"), addr, task })
    }

    /// Waits until the server has stopped.
    pub async fn wait(self) {
        let _ = self.task.await;
    }
}

fn random_token() -> String {
    let mut b = [0u8; 16];
    if aws_lc_rs::rand::fill(&mut b).is_err() {
        // Never expected; still unguessable enough for a loopback page.
        b = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos().to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Only requests addressed to this server by its loopback address.
async fn guard(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let host_ok = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).is_some_and(|h| {
        h == app.host || h == app.host.replace("127.0.0.1", "localhost")
    });
    if !host_ok {
        return (StatusCode::FORBIDDEN, "wrong host").into_response();
    }
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    resp
}

async fn page() -> Response {
    let mut r = Html(PAGE).into_response();
    r.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; media-src 'self'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'",
        ),
    );
    r
}

#[derive(Debug, Serialize)]
struct ClipView {
    id: String,
    info: ClipInfo,
    transcript: Option<String>,
    review: Review,
    /// Playable files, best first.
    media: Vec<String>,
    /// A preview can be made on request (FFmpeg available).
    can_preview: bool,
    published: Vec<Published>,
}

#[derive(Debug, Serialize)]
struct Published {
    file: String,
    url: String,
}

#[derive(Debug, Serialize)]
struct ClipsView {
    channel: String,
    title: Option<String>,
    clips: Vec<ClipView>,
}

async fn clips(State(app): State<Arc<App>>) -> Response {
    let dir = app.recording.clone();
    let can_preview = app.ffmpeg.is_some();
    let r = tokio::task::spawn_blocking(move || -> Result<ClipsView, kickcapture_clips::Error> {
        let list = list_clips(&dir)?;
        let channel = list.first().map(|(_, i)| i.channel.clone()).unwrap_or_default();
        let title = list.first().and_then(|(_, i)| i.title.clone());
        let clips = list
            .into_iter()
            .map(|(p, info)| ClipView {
                id: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                transcript: ClipTranscript::load(&p).ok().flatten().map(|t| t.text),
                review: Review::load(&p).unwrap_or_default(),
                media: MEDIA.iter().filter(|m| p.join(m).is_file() && fresh(&p, m)).map(|m| (*m).to_owned()).collect(),
                can_preview,
                published: kickcapture_youtube::publish::published_videos(&p)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(file, id)| Published { file, url: kickcapture_youtube::video_url(&id) })
                    .collect(),
                info,
            })
            .collect();
        Ok(ClipsView { channel, title, clips })
    })
    .await;
    match r {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A rendered or preview file made after the clip's last cut.
fn fresh(clip: &Path, file: &str) -> bool {
    let m = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    matches!((m(clip.join(CLIP_FILE)), m(clip.join(file))), (Some(c), Some(f)) if f >= c)
}

/// The clip directory for an id from a URL: exactly a clip of this recording.
fn clip_dir(app: &App, id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.len() > 8 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let dir = app.recording.join(kickcapture_clips::CLIPS_DIR).join(id);
    dir.join(kickcapture_clips::CLIP_INFO).is_file().then_some(dir)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    decision: Decision,
    title: Option<String>,
    description: Option<String>,
}

async fn save(State(app): State<Arc<App>>, UrlPath(id): UrlPath<String>, Json(req): Json<SaveRequest>) -> Response {
    let Some(dir) = clip_dir(&app, &id) else { return StatusCode::NOT_FOUND.into_response() };
    let r = tokio::task::spawn_blocking(move || {
        let mut review = Review { decision: req.decision, title: req.title, description: req.description, updated_at: None };
        review.save(&dir).map(|()| review)
    })
    .await;
    match r {
        Ok(Ok(review)) => Json(review).into_response(),
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn media(State(app): State<Arc<App>>, UrlPath((id, file)): UrlPath<(String, String)>, headers: HeaderMap) -> Response {
    let Some(dir) = clip_dir(&app, &id) else { return StatusCode::NOT_FOUND.into_response() };
    if !MEDIA.contains(&file.as_str()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if file == PREVIEW_FILE && !(dir.join(PREVIEW_FILE).is_file() && fresh(&dir, PREVIEW_FILE)) {
        let Some(ff) = &app.ffmpeg else { return (StatusCode::NOT_FOUND, "FFmpeg is needed for previews").into_response() };
        let _one = app.remux.lock().await;
        if !(dir.join(PREVIEW_FILE).is_file() && fresh(&dir, PREVIEW_FILE))
            && let Err(e) = kickcapture_render::remux_to_mp4(ff, &dir, CLIP_FILE, PREVIEW_FILE).await
        {
            return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    }
    serve_file(&dir.join(&file), &headers).await
}

/// A video file with HTTP range support (seeking).
async fn serve_file(path: &Path, headers: &HeaderMap) -> Response {
    let Ok(mut f) = tokio::fs::File::open(path).await else { return StatusCode::NOT_FOUND.into_response() };
    let Ok(len) = f.metadata().await.map(|m| m.len()) else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).map(|r| parse_range(r, len));
    let (status, start, end) = match range {
        None => (StatusCode::OK, 0, len.saturating_sub(1)),
        Some(Some((a, b))) => (StatusCode::PARTIAL_CONTENT, a, b),
        Some(None) => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .body(Body::empty())
                .unwrap_or_default();
        }
    };
    if len == 0 {
        return StatusCode::NO_CONTENT.into_response();
    }
    if f.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let count = end - start + 1;
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(f.take(count)));
    let mut b = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, count.to_string());
    if status == StatusCode::PARTIAL_CONTENT {
        b = b.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"));
    }
    b.body(body).unwrap_or_default()
}

/// `bytes=a-b`, `bytes=a-` or `bytes=-n` against a file of `len` bytes.
/// `None` when it cannot be satisfied (or asks for several ranges).
fn parse_range(h: &str, len: u64) -> Option<(u64, u64)> {
    let spec = h.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || len == 0 {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    let (start, end) = if a.is_empty() {
        let n: u64 = b.parse().ok().filter(|n| *n > 0)?;
        (len.saturating_sub(n), len - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end = if b.is_empty() { len - 1 } else { b.parse::<u64>().ok()?.min(len - 1) };
        (start, end)
    };
    (start <= end && start < len).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=900-", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=500-5000", 1000), Some((500, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("bytes=5-1", 1000), None);
        assert_eq!(parse_range("bytes=0-1,5-6", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
        assert_eq!(random_token().len(), 32);
        assert_ne!(random_token(), random_token());
    }
}
