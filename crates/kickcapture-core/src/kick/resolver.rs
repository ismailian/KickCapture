//! Resolves a live Kick channel to its HLS master playlist.
//!
//! Uses the same public, anonymous endpoint the kick.com web player uses for
//! logged-out viewers (`/api/v2/channels/<slug>/livestream`). No login,
//! cookies or access-control bypass is performed: if Kick refuses the
//! request (e.g. a bot-protection challenge) we report it and stop.

use async_trait::async_trait;
use chrono::Utc;
use reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, HeaderValue, ORIGIN, REFERER};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    Error, Result,
    downloader::retry::RetryPolicy,
    error::Disposition,
    http::{HeaderMap, HttpClient},
    resolver::{ResolvedStream, StreamResolver, discover_qualities},
};

pub const KICK_API_BASE: &str = "https://kick.com/";

#[derive(Debug)]
pub struct KickResolver {
    http: HttpClient,
    channel: String,
    api_base: Url,
}

#[derive(Deserialize)]
struct LivestreamResponse {
    data: Option<LivestreamData>,
}

#[derive(Deserialize)]
struct LivestreamData {
    id: Option<serde_json::Value>,
    playback_url: Option<String>,
    session_title: Option<String>,
    category: Option<Category>,
}

#[derive(Deserialize)]
struct Category {
    name: Option<String>,
}

impl KickResolver {
    /// `channel` must already be normalized ([`super::normalize_channel`]).
    pub fn new(http: HttpClient, channel: String) -> Self {
        Self::with_api_base(http, channel, Url::parse(KICK_API_BASE).expect("static URL"))
    }

    /// Alternate API origin (tests / mirrors).
    pub fn with_api_base(http: HttpClient, channel: String, api_base: Url) -> Self {
        Self { http, channel, api_base }
    }

    fn api_headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(ACCEPT, HeaderValue::from_static("application/json"));
        h.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.9"));
        if let Ok(origin) = HeaderValue::from_str(self.api_base.as_str().trim_end_matches('/')) {
            h.insert(ORIGIN, origin);
        }
        if let Ok(referer) = HeaderValue::from_str(&format!("{}{}", self.api_base, self.channel)) {
            h.insert(REFERER, referer);
        }
        h
    }

    fn playback_headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Ok(origin) = HeaderValue::from_str(self.api_base.as_str().trim_end_matches('/')) {
            h.insert(ORIGIN, origin.clone());
            h.insert(REFERER, origin);
        }
        h
    }
}

#[async_trait]
impl StreamResolver for KickResolver {
    async fn resolve(&self, cancel: &CancellationToken) -> Result<ResolvedStream> {
        let api = self
            .api_base
            .join(&format!("api/v2/channels/{}/livestream", self.channel))
            .map_err(|e| Error::ResolutionFailed(e.to_string()))?;
        let policy = RetryPolicy { max_retries: 4, ..Default::default() };
        let headers = self.api_headers();
        let body = policy
            .run(cancel, |_| self.http.fetch(&api, &headers), |e| {
                matches!(e.disposition(), Disposition::Retry | Disposition::RetryAfter(_))
            })
            .await;
        let body = match body {
            Ok(b) => b.body,
            Err(e) => {
                return Err(match e.http_status() {
                    Some(404) => Error::ChannelNotFound(self.channel.clone()),
                    Some(s @ (401 | 403)) => Error::ResolutionFailed(format!(
                        "Kick refused the livestream API request (HTTP {s}); the endpoint may be \
                         behind a bot-protection challenge from this network"
                    )),
                    _ => e,
                });
            }
        };
        let resp: LivestreamResponse = serde_json::from_slice(&body)
            .map_err(|e| Error::ResolutionFailed(format!("unexpected Kick API response: {e}")))?;
        let Some(data) = resp.data else {
            return Err(Error::ChannelOffline(self.channel.clone()));
        };
        let Some(playback) = data.playback_url.filter(|u| !u.is_empty()) else {
            return Err(Error::ChannelOffline(self.channel.clone()));
        };
        let master = Url::parse(&playback)
            .map_err(|_| Error::ResolutionFailed("Kick returned an invalid playback URL".into()))?;
        if master.scheme() != "https" && self.api_base.scheme() == "https" {
            return Err(Error::ResolutionFailed("Kick returned a non-HTTPS playback URL".into()));
        }
        if !master.path().ends_with(".m3u8") {
            return Err(Error::ResolutionFailed("Kick playback URL is not an HLS playlist".into()));
        }
        let headers = self.playback_headers();
        let available_qualities = discover_qualities(&self.http, &master, &headers, cancel).await?;
        let stream_id = data.id.map(|v| match v {
            serde_json::Value::String(s) => s,
            other => other.to_string(),
        });
        tracing::debug!(channel = %self.channel, qualities = available_qualities.len(), "resolved Kick stream");
        Ok(ResolvedStream {
            channel: self.channel.clone(),
            title: data.session_title,
            category: data.category.and_then(|c| c.name),
            stream_id,
            master_playlist_url: master,
            available_qualities,
            headers,
            resolved_at: Utc::now(),
        })
    }

    fn channel(&self) -> &str {
        &self.channel
    }

    fn persistable_input(&self) -> Option<String> {
        Some(self.channel.clone())
    }

    fn chat_source(&self) -> Option<super::chat::ChatSource> {
        let endpoints = if self.api_base.as_str() == KICK_API_BASE {
            super::chat::ChatEndpoints::default()
        } else {
            // A test / mirror origin serves the realtime API under `realtime/`.
            super::chat::ChatEndpoints {
                channel_api: self.api_base.clone(),
                realtime_api: self.api_base.join("realtime/").ok()?,
                origin: self.api_base.as_str().trim_end_matches('/').to_owned(),
            }
        };
        Some(super::chat::ChatSource { channel: self.channel.clone(), endpoints })
    }
}
