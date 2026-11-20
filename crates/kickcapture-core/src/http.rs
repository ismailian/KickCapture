//! Thin, policy-enforcing wrapper around a pooled `reqwest::Client`.
//!
//! * one connection pool shared by every task (cheap `Clone`)
//! * HTTPS via rustls, HTTP/2 when offered
//! * bounded bodies: a hostile or broken server can never make us buffer an
//!   unbounded response in memory
//! * status codes are mapped onto [`Error::HttpStatus`] with `Retry-After`
//! * URL scheme policy (no `http` unless allowed, never downgrade)

use std::time::Duration;

use bytes::{Bytes, BytesMut};
use futures::StreamExt;
pub use reqwest::header::HeaderMap;
use reqwest::{StatusCode, header};
use url::Url;

use crate::{
    Error, Result,
    config::NetworkSettings,
    downloader::retry::RetryPolicy,
    error::{Disposition, RedactedUrl},
};

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    max_body: u64,
    allow_insecure: bool,
}

/// A fully buffered (bounded) response body plus the final URL after
/// redirects, which is the correct base for relative playlist URIs.
#[derive(Debug)]
pub struct Fetched {
    pub body: Bytes,
    pub final_url: Url,
}

impl HttpClient {
    pub fn new(cfg: &NetworkSettings) -> Result<Self> {
        let ua = cfg.user_agent.as_deref().unwrap_or(DEFAULT_USER_AGENT);
        let client = reqwest::Client::builder()
            .user_agent(ua)
            .connect_timeout(cfg.connect_timeout())
            .timeout(cfg.request_timeout())
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::limited(8))
            .https_only(!cfg.allow_insecure_http)
            .build()
            .map_err(|e| Error::Config(format!("HTTP client: {}", e.without_url())))?;
        Ok(Self { client, max_body: cfg.max_playlist_bytes, allow_insecure: cfg.allow_insecure_http })
    }

    pub fn inner(&self) -> &reqwest::Client {
        &self.client
    }

    /// Validates a URL found in a playlist against the scheme policy.
    /// `parent` is the URL of the document that referenced it.
    pub fn check_url(&self, url: &Url, parent: Option<&Url>) -> Result<()> {
        match url.scheme() {
            "https" => Ok(()),
            "http" if !self.allow_insecure => Err(Error::Unsupported(format!(
                "insecure http URL {} (set network.allow_insecure_http to permit)",
                RedactedUrl::new(url)
            ))),
            "http" if parent.is_some_and(|p| p.scheme() == "https") => Err(Error::Playlist(format!(
                "refusing https -> http downgrade for {}",
                RedactedUrl::new(url)
            ))),
            "http" => Ok(()),
            other => Err(Error::Unsupported(format!("URL scheme `{other}`"))),
        }
    }

    /// Sends a GET and maps non-success statuses to errors.
    pub async fn send(&self, url: &Url, headers: &HeaderMap) -> Result<reqwest::Response> {
        let resp = self
            .client
            .get(url.clone())
            .headers(headers.clone())
            .send()
            .await
            .map_err(|e| Error::from_reqwest(e, url))?;
        check_status(resp, url)
    }

    /// GET with a bounded, fully buffered body (playlists, API JSON).
    pub async fn fetch(&self, url: &Url, headers: &HeaderMap) -> Result<Fetched> {
        let resp = self.send(url, headers).await?;
        let final_url = resp.url().clone();
        let limit = self.max_body;
        if resp.content_length().is_some_and(|l| l > limit) {
            return Err(Error::TooLarge { url: RedactedUrl::new(url), limit });
        }
        let mut buf = BytesMut::with_capacity(resp.content_length().unwrap_or(16 * 1024).min(limit) as usize);
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| Error::from_reqwest(e, url))?;
            if buf.len() as u64 + chunk.len() as u64 > limit {
                return Err(Error::TooLarge { url: RedactedUrl::new(url), limit });
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(Fetched { body: buf.freeze(), final_url })
    }

    /// [`Self::fetch`] decoded as UTF-8 text.
    pub async fn fetch_text(&self, url: &Url, headers: &HeaderMap) -> Result<(String, Url)> {
        let f = self.fetch(url, headers).await?;
        let text = String::from_utf8(f.body.into())
            .map_err(|_| Error::Playlist(format!("{} is not valid UTF-8", RedactedUrl::new(url))))?;
        Ok((text, f.final_url))
    }

    /// [`Self::fetch_text`] with retries for transient failures. Permanent
    /// failures (403/404/...) are returned immediately to the caller, which
    /// knows how to react (re-resolve, check availability, ...).
    pub async fn fetch_text_retry(
        &self,
        url: &Url,
        headers: &HeaderMap,
        policy: &RetryPolicy,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(String, Url)> {
        policy
            .run(cancel, |_| self.fetch_text(url, headers), |e| {
                matches!(e.disposition(), Disposition::Retry | Disposition::RetryAfter(_))
            })
            .await
    }

    /// Fetches and parses a playlist, retrying transient failures *and*
    /// unparsable bodies: CDNs occasionally answer `200` with an HTML error
    /// page or a cut-off body, which must not abort a recording on its own.
    pub async fn fetch_parsed<T>(
        &self,
        url: &Url,
        headers: &HeaderMap,
        policy: &RetryPolicy,
        cancel: &tokio_util::sync::CancellationToken,
        parse: impl Fn(&str, &Url) -> Result<T>,
    ) -> Result<(T, Url)> {
        policy
            .run(
                cancel,
                |_| async {
                    let (text, final_url) = self.fetch_text(url, headers).await?;
                    Ok((parse(&text, &final_url)?, final_url))
                },
                |e| {
                    matches!(e, Error::Playlist(_))
                        || matches!(e.disposition(), Disposition::Retry | Disposition::RetryAfter(_))
                },
            )
            .await
    }
}

/// `Retry-After` is either delta-seconds or an HTTP date (RFC 9110 10.2.3).
pub(crate) fn parse_retry_after(v: &str) -> Option<Duration> {
    let v = v.trim();
    if let Ok(secs) = v.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let when = chrono::DateTime::parse_from_rfc2822(v).ok()?;
    let delta = when.with_timezone(&chrono::Utc) - chrono::Utc::now();
    Some(delta.to_std().unwrap_or(Duration::ZERO))
}

fn check_status(resp: reqwest::Response, url: &Url) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let retry_after = if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        resp.headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after)
            .map(|d| d.min(Duration::from_secs(300)))
    } else {
        None
    };
    Err(Error::HttpStatus { status: status.as_u16(), url: RedactedUrl::new(url), retry_after })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_forms() {
        assert_eq!(parse_retry_after("120"), Some(Duration::from_secs(120)));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), Some(Duration::ZERO));
        let future = (chrono::Utc::now() + chrono::Duration::seconds(90)).to_rfc2822();
        let d = parse_retry_after(&future).unwrap();
        assert!((85..=90).contains(&d.as_secs()), "{d:?}");
        assert_eq!(parse_retry_after("soon"), None);
    }
}
