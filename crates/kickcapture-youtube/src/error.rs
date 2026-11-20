use std::time::Duration;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "no YouTube OAuth client configured: set youtube.client_id and youtube.client_secret in the \
         config file (or KICKCAPTURE_YOUTUBE_CLIENT_ID / KICKCAPTURE_YOUTUBE_CLIENT_SECRET)"
    )]
    NoClient,

    #[error("not signed in to YouTube; run `kickcapture youtube login`")]
    NotLoggedIn,

    #[error("YouTube sign-in is no longer valid ({0}); run `kickcapture youtube login` again")]
    ReauthRequired(String),

    #[error("authorization failed: {0}")]
    OAuth(String),

    #[error("YouTube API error {status}{}: {message}", reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default())]
    Api {
        status: u16,
        reason: Option<String>,
        message: String,
        retry_after: Option<Duration>,
    },

    #[error("network error talking to {host}: {kind}")]
    Network { host: String, kind: String },

    #[error("unexpected response from YouTube: {0}")]
    Protocol(String),

    #[error("cannot upload this recording: {0}")]
    Recording(String),

    #[error("configuration error: {0}")]
    Config(String),

    #[error("I/O error while {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    #[error("operation cancelled")]
    Cancelled,
}

impl Error {
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io { context: context.into(), source }
    }

    pub(crate) fn network(url: &url::Url, err: &reqwest::Error) -> Self {
        let kind = if err.is_timeout() {
            "timeout"
        } else if err.is_connect() {
            "connection failed"
        } else if err.is_body() || err.is_decode() || err.is_request() {
            "connection interrupted"
        } else {
            "request failed"
        };
        // Only the host: upload session URIs carry an upload id that grants
        // write access to the session.
        Self::Network { host: url.host_str().unwrap_or("?").to_owned(), kind: kind.into() }
    }

    /// Transient failures worth retrying with backoff.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Network { .. } => true,
            Self::Api { status, reason, .. } => {
                matches!(status, 408 | 429 | 500..=599)
                    || reason.as_deref().is_some_and(|r| matches!(r, "rateLimitExceeded" | "userRateLimitExceeded" | "backendError"))
            }
            _ => false,
        }
    }

    pub(crate) fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Api { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

impl From<kickcapture_core::Error> for Error {
    fn from(e: kickcapture_core::Error) -> Self {
        match e {
            kickcapture_core::Error::Io { context, source } => Self::Io { context, source },
            kickcapture_core::Error::Cancelled => Self::Cancelled,
            other => Self::Recording(other.to_string()),
        }
    }
}
