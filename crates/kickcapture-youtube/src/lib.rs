//! YouTube publishing for KickCapture recordings.
//!
//! ```text
//! oauth     (installed-app flow: loopback redirect + PKCE, token refresh)
//!   +- loopback   one-shot 127.0.0.1 listener that receives the auth code
//!   +- token      refresh token on disk, owner-only permissions
//! upload    (YouTube Data API v3 resumable upload, chunked, crash-safe)
//! metadata  (title / description / tags from templates, YouTube limits)
//! publish   (recording directory -> uploads, state in `youtube.json`)
//! ```
//!
//! Secrets (tokens, client secret, upload session URIs) never reach a log
//! line or an error message.

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations, rust_2018_idioms)]

pub mod error;
mod loopback;
pub mod metadata;
pub mod oauth;
pub mod publish;
mod secure_fs;
pub mod token;
pub mod upload;

pub use error::{Error, Result};
pub use oauth::{Endpoints, OAuthClient};
pub use publish::{PublishItem, PublishOptions, PublishedVideo, Publisher};
pub use token::TokenStore;

/// The only scope requested: upload videos. No read or manage access.
pub const UPLOAD_SCOPE: &str = "https://www.googleapis.com/auth/youtube.upload";

/// `https://youtu.be/<id>`.
pub fn video_url(id: &str) -> String {
    format!("https://youtu.be/{id}")
}
