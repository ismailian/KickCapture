//! Structured error type shared by the whole engine.
//!
//! Errors never carry full URLs: Kick/IVS playback URLs embed signed tokens in
//! both the query string and the path, so every URL is wrapped in
//! [`RedactedUrl`] before it can reach a log line or an error message.

use std::{fmt, time::Duration};

use url::Url;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid channel identifier `{0}`")]
    InvalidChannel(String),

    #[error("channel `{0}` is not live")]
    ChannelOffline(String),

    #[error("channel `{0}` does not exist")]
    ChannelNotFound(String),

    #[error("failed to resolve stream: {0}")]
    ResolutionFailed(String),

    #[error("no stream quality matches `{requested}` (available: {available})")]
    NoAvailableQuality { requested: String, available: String },

    #[error("invalid playlist: {0}")]
    Playlist(String),

    #[error("HTTP {status} from {url}")]
    HttpStatus {
        status: u16,
        url: RedactedUrl,
        retry_after: Option<Duration>,
    },

    #[error("network error ({kind}) for {url}")]
    Network { url: RedactedUrl, kind: String },

    #[error("response from {url} exceeds the {limit} byte limit")]
    TooLarge { url: RedactedUrl, limit: u64 },

    #[error("invalid media data: {0}")]
    InvalidMedia(String),

    #[error("unsupported stream: {0}")]
    Unsupported(String),

    #[error("I/O error while {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    #[error("manifest error: {0}")]
    Manifest(String),

    #[error("configuration error: {0}")]
    Config(String),

    #[error("recording assembly failed: {0}")]
    Assembly(String),

    #[error("recording recovery failed: {0}")]
    Recovery(String),

    #[error("not enough disk space: {0}")]
    DiskSpace(String),

    #[error("operation cancelled")]
    Cancelled,
}

/// What a caller should do after an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// Transient: retry with backoff.
    Retry,
    /// Rate limited: retry after (at least) the given delay.
    RetryAfter(Duration),
    /// The URL / authorization expired: re-resolve before retrying.
    Reauthorize,
    /// The resource is gone (404/410): consult the playlist.
    Gone,
    /// Permanent: stop and report.
    Fatal,
}

impl Error {
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io { context: context.into(), source }
    }

    /// Classifies the error according to the README retry table.
    pub fn disposition(&self) -> Disposition {
        match self {
            Self::Network { .. } | Self::InvalidMedia(_) => Disposition::Retry,
            Self::HttpStatus { status, retry_after, .. } => match *status {
                429 => Disposition::RetryAfter(retry_after.unwrap_or(Duration::from_secs(5))),
                408 | 425 | 500..=599 => Disposition::Retry,
                401 | 403 => Disposition::Reauthorize,
                404 | 410 => Disposition::Gone,
                _ => Disposition::Fatal,
            },
            _ => Disposition::Fatal,
        }
    }

    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::HttpStatus { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub(crate) fn from_reqwest(err: reqwest::Error, url: &Url) -> Self {
        let kind = if err.is_timeout() {
            "timeout".to_owned()
        } else if err.is_connect() {
            "connection failed".to_owned()
        } else if err.is_body() || err.is_decode() {
            "connection interrupted".to_owned()
        } else if err.is_redirect() {
            "redirect loop".to_owned()
        } else {
            // `without_url` guarantees reqwest's Display does not print the URL.
            err.without_url().to_string()
        };
        Self::Network { url: RedactedUrl::new(url), kind }
    }
}

/// A URL reduced to something safe to log: scheme, host and a truncated
/// final path component. Query strings and the rest of the path are dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedUrl(Box<str>);

impl RedactedUrl {
    pub fn new(url: &Url) -> Self {
        let host = url.host_str().unwrap_or("?");
        let last = url
            .path_segments()
            .and_then(|mut s| s.next_back())
            .unwrap_or_default();
        let last = if last.chars().count() > 24 {
            let cut: String = last.chars().take(12).collect();
            let ext = last.rsplit_once('.').map(|(_, e)| e).filter(|e| e.len() <= 5);
            match ext {
                Some(ext) => format!("{cut}….{ext}"),
                None => format!("{cut}…"),
            }
        } else {
            last.to_owned()
        };
        let query = if url.query().is_some() { "?…" } else { "" };
        Self(format!("{}://{host}/…/{last}{query}", url.scheme()).into_boxed_str())
    }
}

impl From<&Url> for RedactedUrl {
    fn from(value: &Url) -> Self {
        Self::new(value)
    }
}

impl fmt::Display for RedactedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for RedactedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_drops_tokens() {
        let url = Url::parse(
            "https://video-weaver.fra05.hls.live-video.net/v1/playlist/CvsEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA.m3u8?token=secret",
        )
        .unwrap();
        let shown = RedactedUrl::new(&url).to_string();
        assert!(!shown.contains("secret"));
        assert!(!shown.contains("CvsEAAAAAAAAAAAAAAAAAAAA"));
        assert!(shown.starts_with("https://video-weaver.fra05.hls.live-video.net/"));
        assert!(shown.ends_with(".m3u8?…"));
    }

    #[test]
    fn dispositions_follow_policy() {
        let u = RedactedUrl(Box::from("x"));
        let e = |status| Error::HttpStatus { status, url: u.clone(), retry_after: None };
        assert_eq!(e(503).disposition(), Disposition::Retry);
        assert_eq!(e(403).disposition(), Disposition::Reauthorize);
        assert_eq!(e(404).disposition(), Disposition::Gone);
        assert_eq!(e(400).disposition(), Disposition::Fatal);
        assert!(matches!(e(429).disposition(), Disposition::RetryAfter(_)));
    }
}
