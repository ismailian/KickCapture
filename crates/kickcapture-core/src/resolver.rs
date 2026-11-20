//! Provider abstraction. The recorder only sees [`StreamResolver`]; Kick is
//! one implementation, a raw HLS URL is another. Swapping or fixing a
//! provider never touches the HLS engine.

use std::{fmt, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    Error, Result,
    downloader::retry::RetryPolicy,
    error::RedactedUrl,
    hls::{Playlist, parse},
    http::{HeaderMap, HttpClient},
    kick::{KickResolver, normalize_channel},
    stream::{StreamQuality, qualities_from_master},
};

#[async_trait]
pub trait StreamResolver: Send + Sync + fmt::Debug {
    /// Resolves the configured source into a playable stream. Called again
    /// whenever playback URLs expire (HTTP 403) or the stream disappears.
    async fn resolve(&self, cancel: &CancellationToken) -> Result<ResolvedStream>;

    /// Stable identifier of the source (channel slug, or host for raw URLs),
    /// safe to use as a directory name.
    fn channel(&self) -> &str;

    /// Value persisted for `recover`: the channel slug for Kick; raw URLs are
    /// credentials and are never persisted.
    fn persistable_input(&self) -> Option<String>;

    /// Chat that can be recorded alongside the video (Kick channels).
    fn chat_source(&self) -> Option<crate::kick::chat::ChatSource> {
        None
    }
}

/// Result of a resolution. Contains credentials (signed URLs, headers), so
/// `Debug` is redacted.
#[derive(Clone)]
pub struct ResolvedStream {
    pub channel: String,
    pub title: Option<String>,
    pub category: Option<String>,
    /// Provider stream/session id; a change means a new broadcast.
    pub stream_id: Option<String>,
    pub master_playlist_url: Url,
    pub available_qualities: Vec<StreamQuality>,
    /// Extra request context required by the CDN.
    pub headers: HeaderMap,
    pub resolved_at: DateTime<Utc>,
}

impl fmt::Debug for ResolvedStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedStream")
            .field("channel", &self.channel)
            .field("title", &self.title)
            .field("stream_id", &self.stream_id)
            .field("master_playlist_url", &RedactedUrl::new(&self.master_playlist_url))
            .field("available_qualities", &self.available_qualities)
            .field("headers", &format_args!("<{} redacted>", self.headers.len()))
            .finish()
    }
}

/// Fetches `url` and turns it into a quality list. A media playlist given
/// directly becomes a single `source` quality.
pub async fn discover_qualities(
    http: &HttpClient,
    url: &Url,
    headers: &HeaderMap,
    cancel: &CancellationToken,
) -> Result<Vec<StreamQuality>> {
    let policy = RetryPolicy { max_retries: 3, ..Default::default() };
    let (playlist, final_url) = http.fetch_parsed(url, headers, &policy, cancel, parse).await?;
    match playlist {
        Playlist::Master(m) => {
            let qualities = qualities_from_master(&m);
            for q in &qualities {
                http.check_url(&q.playlist_url, Some(&final_url))?;
            }
            Ok(qualities)
        }
        Playlist::Media(_) => Ok(vec![StreamQuality {
            name: "source".into(),
            width: None,
            height: None,
            frame_rate: None,
            bandwidth: None,
            codecs: None,
            playlist_url: final_url,
        }]),
    }
}

/// Records an arbitrary HLS URL (master or media playlist). Useful for
/// testing and as a fallback when a provider integration breaks.
#[derive(Debug)]
pub struct DirectHlsResolver {
    http: HttpClient,
    url: Url,
    label: String,
}

impl DirectHlsResolver {
    pub fn new(http: HttpClient, url: Url) -> Result<Self> {
        http.check_url(&url, None)?;
        let label: String = url
            .host_str()
            .unwrap_or("stream")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
            .take(64)
            .collect();
        Ok(Self { http, url, label })
    }
}

#[async_trait]
impl StreamResolver for DirectHlsResolver {
    async fn resolve(&self, cancel: &CancellationToken) -> Result<ResolvedStream> {
        let headers = HeaderMap::new();
        let available_qualities = match discover_qualities(&self.http, &self.url, &headers, cancel).await {
            Err(e) if e.http_status() == Some(404) => return Err(Error::ChannelOffline(self.label.clone())),
            r => r?,
        };
        Ok(ResolvedStream {
            channel: self.label.clone(),
            title: None,
            category: None,
            stream_id: None,
            master_playlist_url: self.url.clone(),
            available_qualities,
            headers,
            resolved_at: Utc::now(),
        })
    }

    fn channel(&self) -> &str {
        &self.label
    }

    fn persistable_input(&self) -> Option<String> {
        None
    }
}

/// Picks the resolver for user input: an `.m3u8` (or any non-Kick) URL is
/// recorded directly; anything else is treated as a Kick channel.
pub fn resolver_for_input(input: &str, http: HttpClient) -> Result<Arc<dyn StreamResolver>> {
    let trimmed = input.trim();
    if let Ok(url) = Url::parse(trimmed) {
        let is_kick = url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("kick.com") || h.eq_ignore_ascii_case("www.kick.com"));
        if !is_kick {
            return Ok(Arc::new(DirectHlsResolver::new(http, url)?));
        }
    }
    let channel = normalize_channel(trimmed)?;
    Ok(Arc::new(KickResolver::new(http, channel)))
}
