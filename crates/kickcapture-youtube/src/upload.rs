//! YouTube Data API v3 resumable upload.
//!
//! 1. `POST upload/youtube/v3/videos?uploadType=resumable` with the video
//!    resource returns a session URI (`Location`), valid for about a week.
//! 2. The file is sent in `PUT` chunks (`Content-Range: bytes a-b/total`,
//!    multiples of 256 KiB). `308` means "continue at `Range` + 1".
//! 3. After any failure the server is asked how much it has
//!    (`Content-Range: bytes */total`), and the upload continues from there.
//!    The session URI is persisted by the caller, so even a crash or a
//!    reboot resumes instead of starting over.
//!
//! The session URI grants write access to the upload, so it is never logged
//! and must point at the same origin as the upload endpoint.

use std::{
    fmt,
    io::SeekFrom,
    path::Path,
    time::Duration,
};

use chrono::{DateTime, Utc};
use kickcapture_core::downloader::retry::RetryPolicy;
use reqwest::{StatusCode, header};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{Error, Result, metadata::VideoMetadata, oauth::Credentials};

/// Google keeps a session for about a week; older ones are not attempted.
const SESSION_MAX_AGE: chrono::Duration = chrono::Duration::days(6);
/// Fresh sessions after the previous one expired, per upload.
const MAX_SESSION_RESTARTS: u32 = 3;
/// Token refreshes without progress before giving up.
const MAX_AUTH_REFRESHES: u32 = 2;

/// A persisted resumable-upload session.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionState {
    pub uri: String,
    pub created_at: DateTime<Utc>,
}

impl fmt::Debug for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionState").field("uri", &"<redacted>").field("created_at", &self.created_at).finish()
    }
}

#[derive(Debug, Clone)]
pub struct UploadConfig {
    /// Bytes per `PUT` (multiple of 256 KiB).
    pub chunk_size: u64,
    pub notify_subscribers: bool,
    /// Backoff for transient failures; `max_retries` counts consecutive
    /// failures without progress.
    pub retry: RetryPolicy,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            chunk_size: 16 * 1024 * 1024,
            notify_subscribers: false,
            retry: RetryPolicy {
                max_retries: 10,
                initial_delay: Duration::from_secs(1),
                max_delay: Duration::from_secs(60),
                jitter: true,
            },
        }
    }
}

/// What the server reported about a session.
#[derive(Debug, PartialEq, Eq)]
enum Status {
    /// Bytes `0..n` are stored; continue at `n`.
    Offset(u64),
    /// Upload finished; the new video id.
    Done(String),
    /// The session no longer exists; start a new one.
    Expired,
}

/// Callbacks the uploader reports to.
pub trait UploadObserver: Send + Sync {
    /// `sent` of `total` bytes are confirmed by the server.
    fn progress(&self, sent: u64, total: u64);
    /// The session changed (new, or `None` once it is no longer usable);
    /// persist it so a later run can resume.
    fn session_changed(&self, session: Option<&SessionState>) -> Result<()>;
}

#[derive(Debug)]
pub struct Uploader<'a> {
    creds: &'a Credentials,
    cfg: &'a UploadConfig,
}

impl<'a> Uploader<'a> {
    pub fn new(creds: &'a Credentials, cfg: &'a UploadConfig) -> Self {
        Self { creds, cfg }
    }

    /// Uploads `path` (resuming `session` if given) and returns the video id.
    pub async fn upload(
        &self,
        path: &Path,
        content_type: &str,
        meta: &VideoMetadata,
        mut session: Option<SessionState>,
        observer: &dyn UploadObserver,
        cancel: &CancellationToken,
    ) -> Result<String> {
        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
        let size = file
            .metadata()
            .await
            .map_err(|e| Error::io(format!("reading {}", path.display()), e))?
            .len();
        if size == 0 {
            return Err(Error::Recording(format!("{} is empty", path.display())));
        }
        if let Some(s) = &session {
            if Utc::now() - s.created_at > SESSION_MAX_AGE {
                session = None;
            } else if self.session_url(s).is_err() {
                // A stored session must point at the upload endpoint; the
                // bearer token is never sent anywhere else.
                tracing::warn!(file = %path.display(), "ignoring a stored upload session for another host");
                session = None;
            }
            if session.is_none() {
                observer.session_changed(None)?;
            }
        }

        // `None`: unknown, ask the server first.
        let mut offset: Option<u64> = None;
        let mut confirmed = 0u64;
        let mut failures = 0u32;
        let mut refreshes = 0u32;
        let mut restarts = 0u32;
        let mut force_refresh = false;
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let step = async {
                let token = self.creds.access_token(std::mem::take(&mut force_refresh)).await?;
                match (&session, offset) {
                    (None, _) => {
                        let s = self.start(&token, meta, size, content_type).await?;
                        Ok(Err(s))
                    }
                    (Some(s), Some(o)) if o < size => {
                        self.put_chunk(&token, s, &mut file, o, size).await.map(Ok)
                    }
                    (Some(s), _) => self.query(&token, s, size).await.map(Ok),
                }
            };
            let step = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(Error::Cancelled),
                r = step => r,
            };
            let err = match step {
                Ok(Err(new_session)) => {
                    tracing::info!(file = %path.display(), size, "started a YouTube upload session");
                    observer.session_changed(Some(&new_session))?;
                    session = Some(new_session);
                    offset = Some(0);
                    continue;
                }
                Ok(Ok(Status::Done(id))) => {
                    observer.progress(size, size);
                    return Ok(id);
                }
                Ok(Ok(Status::Offset(n))) => {
                    let n = n.min(size);
                    // After a status query the server's word is final; after
                    // a chunk it must have moved forward.
                    let accepted = match offset {
                        None => n < size,
                        Some(sent_from) => n > sent_from,
                    };
                    if accepted {
                        if n > confirmed {
                            failures = 0;
                            refreshes = 0;
                        }
                        confirmed = n;
                        offset = Some(n);
                        observer.progress(n, size);
                        continue;
                    }
                    Error::Protocol("the server did not store the uploaded data".into())
                }
                Ok(Ok(Status::Expired)) => {
                    restarts += 1;
                    if restarts > MAX_SESSION_RESTARTS {
                        return Err(Error::Protocol("the upload session keeps expiring".into()));
                    }
                    tracing::warn!(file = %path.display(), "upload session expired; starting over");
                    observer.session_changed(None)?;
                    session = None;
                    offset = None;
                    confirmed = 0;
                    observer.progress(0, size);
                    continue;
                }
                Err(Error::Api { status: 401, .. }) if refreshes < MAX_AUTH_REFRESHES => {
                    refreshes += 1;
                    force_refresh = true;
                    offset = None;
                    continue;
                }
                Err(e) if e.is_transient() || matches!(e, Error::Protocol(_)) => e,
                Err(e) => return Err(e),
            };
            failures += 1;
            if failures > self.cfg.retry.max_retries {
                return Err(err);
            }
            let wait = self.cfg.retry.delay(failures).max(err.retry_after().unwrap_or_default());
            tracing::warn!(error = %err, attempt = failures, wait_ms = wait.as_millis() as u64, "upload interrupted; resuming");
            offset = None;
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(Error::Cancelled),
                () = tokio::time::sleep(wait) => {}
            }
        }
    }

    async fn start(&self, token: &str, meta: &VideoMetadata, size: u64, content_type: &str) -> Result<SessionState> {
        let mut url = self.creds.client().endpoints().upload.join("upload/youtube/v3/videos").expect("static path");
        url.query_pairs_mut()
            .append_pair("uploadType", "resumable")
            .append_pair("part", "snippet,status,recordingDetails")
            .append_pair("notifySubscribers", if self.cfg.notify_subscribers { "true" } else { "false" });
        let resp = self
            .http()
            .post(url.clone())
            .bearer_auth(token)
            .header("X-Upload-Content-Length", size)
            .header("X-Upload-Content-Type", content_type)
            .json(&meta.to_resource())
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| Error::network(&url, &e))?;
        if !resp.status().is_success() {
            return Err(api_error(resp).await);
        }
        let location = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| Error::Protocol("no upload session URI".into()))?;
        let session = url.join(location).map_err(|_| Error::Protocol("invalid upload session URI".into()))?;
        let state = SessionState { uri: session.into(), created_at: Utc::now() };
        self.session_url(&state)?;
        Ok(state)
    }

    async fn query(&self, token: &str, s: &SessionState, size: u64) -> Result<Status> {
        let url = self.session_url(s)?;
        let resp = self
            .http()
            .put(url.clone())
            .bearer_auth(token)
            .header(header::CONTENT_RANGE, format!("bytes */{size}"))
            .header(header::CONTENT_LENGTH, 0)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| Error::network(&url, &e))?;
        status_of(resp).await
    }

    async fn put_chunk(
        &self,
        token: &str,
        s: &SessionState,
        file: &mut tokio::fs::File,
        offset: u64,
        size: u64,
    ) -> Result<Status> {
        let len = self.cfg.chunk_size.min(size - offset);
        let mut buf = vec![0u8; len as usize];
        file.seek(SeekFrom::Start(offset)).await.map_err(|e| Error::io("seeking in the upload file", e))?;
        file.read_exact(&mut buf).await.map_err(|e| Error::io("reading the upload file", e))?;
        let url = self.session_url(s)?;
        // Generous: 60 s plus 32 KiB/s for the chunk itself.
        let timeout = Duration::from_secs(60 + len / (32 * 1024));
        let resp = self
            .http()
            .put(url.clone())
            .bearer_auth(token)
            .header(header::CONTENT_RANGE, format!("bytes {offset}-{}/{size}", offset + len - 1))
            .body(buf)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| Error::network(&url, &e))?;
        status_of(resp).await
    }

    fn http(&self) -> &reqwest::Client {
        self.creds.client().http()
    }

    /// The session URI, which must share the upload endpoint's origin.
    fn session_url(&self, s: &SessionState) -> Result<Url> {
        let url = Url::parse(&s.uri).map_err(|_| Error::Protocol("invalid upload session URI".into()))?;
        if url.origin() != self.creds.client().endpoints().upload.origin() {
            return Err(Error::Protocol("the upload session points to an unexpected host".into()));
        }
        Ok(url)
    }
}

async fn status_of(resp: reqwest::Response) -> Result<Status> {
    match resp.status() {
        StatusCode::OK | StatusCode::CREATED => {
            #[derive(Deserialize)]
            struct Video {
                id: String,
            }
            let bytes = resp.bytes().await.map_err(|_| Error::Protocol("upload response was cut off".into()))?;
            let v: Video = serde_json::from_slice(&bytes)
                .map_err(|_| Error::Protocol("the finished upload returned no video id".into()))?;
            if v.id.is_empty() || !v.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return Err(Error::Protocol("the finished upload returned an invalid video id".into()));
            }
            Ok(Status::Done(v.id))
        }
        StatusCode::PERMANENT_REDIRECT => Ok(Status::Offset(next_offset(resp.headers()))),
        StatusCode::NOT_FOUND | StatusCode::GONE => Ok(Status::Expired),
        _ => Err(api_error(resp).await),
    }
}

/// `Range: bytes=0-N` -> `N + 1`; no header -> nothing stored yet.
fn next_offset(headers: &header::HeaderMap) -> u64 {
    headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().strip_prefix("bytes="))
        .and_then(|r| r.split_once('-'))
        .and_then(|(_, end)| end.trim().parse::<u64>().ok())
        .and_then(|end| end.checked_add(1))
        .unwrap_or(0)
}

/// Maps a Google API error body (`{"error":{"code","message","errors":[{"reason"}]}}`).
pub(crate) async fn api_error(resp: reqwest::Response) -> Error {
    #[derive(Deserialize)]
    struct Body {
        error: Inner,
    }
    #[derive(Deserialize)]
    struct Inner {
        message: Option<String>,
        #[serde(default)]
        errors: Vec<Detail>,
    }
    #[derive(Deserialize)]
    struct Detail {
        reason: Option<String>,
    }
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| Duration::from_secs(s.min(600)));
    let body = resp.bytes().await.unwrap_or_default();
    let parsed: Option<Body> = serde_json::from_slice(&body).ok();
    let reason = parsed.as_ref().and_then(|b| b.error.errors.iter().find_map(|d| d.reason.clone()));
    let message = parsed.and_then(|b| b.error.message).unwrap_or_else(|| "request failed".into());
    let message = match reason.as_deref() {
        Some("quotaExceeded") => "the Google Cloud project's daily YouTube API quota is used up; try again tomorrow".into(),
        Some("uploadLimitExceeded") => "this YouTube channel has reached its upload limit for now".into(),
        Some("youtubeSignupRequired") => "the signed-in Google account has no YouTube channel yet".into(),
        _ => message.chars().filter(|c| !c.is_control()).take(300).collect(),
    };
    Error::Api { status, reason, message, retry_after }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_header_parsing() {
        let mut h = header::HeaderMap::new();
        assert_eq!(next_offset(&h), 0);
        h.insert(header::RANGE, "bytes=0-262143".parse().unwrap());
        assert_eq!(next_offset(&h), 262_144);
        h.insert(header::RANGE, "bytes=0-18446744073709551615".parse().unwrap());
        assert_eq!(next_offset(&h), 0);
        h.insert(header::RANGE, "garbage".parse().unwrap());
        assert_eq!(next_offset(&h), 0);
    }

    #[test]
    fn session_state_debug_is_redacted() {
        let s = SessionState { uri: "https://www.googleapis.com/upload?upload_id=SECRET".into(), created_at: Utc::now() };
        assert!(!format!("{s:?}").contains("SECRET"));
    }
}
