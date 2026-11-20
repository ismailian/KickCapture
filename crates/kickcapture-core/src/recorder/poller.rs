//! Playlist poller task: refreshes the media playlist at an adaptive
//! interval, re-resolves expired playback URLs, and detects stream end.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::EndReason;
use crate::{
    Error,
    downloader::retry::RetryPolicy,
    error::Disposition,
    hls::{MediaPlaylist, parse_media_playlist},
    http::{HeaderMap, HttpClient},
    monitor::Metrics,
    resolver::StreamResolver,
    stream::select_quality,
};

#[derive(Debug)]
pub(super) enum PollEvent {
    Playlist(MediaPlaylist),
    /// Re-resolution found a different broadcast.
    NewStream { stream_id: Option<String> },
    /// Fresh request context after a re-resolution.
    Headers(HeaderMap),
    Recovering(String),
    Healthy,
    Ended(EndReason),
    Failed(Error),
}

pub(super) struct Poller {
    pub http: HttpClient,
    pub resolver: Arc<dyn StreamResolver>,
    pub quality: String,
    pub media_url: Url,
    pub headers: HeaderMap,
    pub stream_id: Option<String>,
    pub tx: mpsc::Sender<PollEvent>,
    pub reauth: Arc<Notify>,
    pub cancel: CancellationToken,
    pub metrics: Arc<Metrics>,
    pub offline_grace: Duration,
}

const MIN_INTERVAL: Duration = Duration::from_millis(500);
const MAX_INTERVAL: Duration = Duration::from_secs(10);
const STALE_AFTER: Duration = Duration::from_secs(30);
const MAX_PARSE_FAILURES: u32 = 5;

impl Poller {
    pub async fn run(mut self) {
        let policy = RetryPolicy { max_retries: 3, max_delay: Duration::from_secs(4), ..Default::default() };
        let mut need_resolve = false;
        let mut offline_since: Option<Instant> = None;
        let mut last_seq: Option<u64> = None;
        let mut last_change = Instant::now();
        let mut parse_failures = 0u32;
        let mut recovering = false;

        loop {
            if self.cancel.is_cancelled() {
                return;
            }
            let wait;
            if need_resolve {
                match self.reresolve().await {
                    Ok(()) => {
                        need_resolve = false;
                        offline_since = None;
                    }
                    Err(Error::Cancelled) => return,
                    Err(Error::ChannelOffline(_) | Error::ChannelNotFound(_)) => {
                        let since = *offline_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= self.offline_grace {
                            let _ = self.tx.send(PollEvent::Ended(EndReason::StreamOffline)).await;
                            return;
                        }
                        self.notify_recovering(&mut recovering, "stream offline, waiting for it to return").await;
                    }
                    Err(e @ (Error::NoAvailableQuality { .. } | Error::Unsupported(_))) => {
                        let _ = self.tx.send(PollEvent::Failed(e)).await;
                        return;
                    }
                    Err(e) => {
                        self.notify_recovering(&mut recovering, &format!("re-resolve failed: {e}")).await;
                    }
                }
                if need_resolve {
                    if !self.sleep(Duration::from_secs(5)).await {
                        return;
                    }
                    continue;
                }
            }

            let started = Instant::now();
            match self.http.fetch_text_retry(&self.media_url, &self.headers, &policy, &self.cancel).await {
                Ok((text, final_url)) => match parse_media_playlist(&text, &final_url) {
                    Ok(pl) => {
                        parse_failures = 0;
                        offline_since = None;
                        Metrics::add(&self.metrics.playlist_reloads, 1);
                        if recovering {
                            recovering = false;
                            let _ = self.tx.send(PollEvent::Healthy).await;
                        }
                        let changed = pl.last_sequence() != last_seq;
                        if changed {
                            last_seq = pl.last_sequence();
                            last_change = Instant::now();
                        } else if last_change.elapsed() > STALE_AFTER {
                            // Kick does not always publish ENDLIST: ask the
                            // provider whether the broadcast is still live.
                            tracing::info!("playlist has not advanced for {}s; re-checking stream", STALE_AFTER.as_secs());
                            last_change = Instant::now();
                            need_resolve = true;
                        }
                        let target = crate::util::secs_f64(pl.target_duration).clamp(Duration::from_millis(500), Duration::from_secs(30));
                        let end = pl.end_list;
                        // RFC 8216 6.3.4: reload after the target duration, or
                        // half of it when the playlist did not change.
                        wait = if changed { target } else { target / 2 };
                        if self.tx.send(PollEvent::Playlist(pl)).await.is_err() {
                            return;
                        }
                        if end {
                            let _ = self.tx.send(PollEvent::Ended(EndReason::StreamEnded)).await;
                            return;
                        }
                    }
                    Err(e) => {
                        parse_failures += 1;
                        tracing::warn!(error = %e, parse_failures, "invalid media playlist");
                        if parse_failures >= MAX_PARSE_FAILURES {
                            let _ = self.tx.send(PollEvent::Failed(e)).await;
                            return;
                        }
                        wait = Duration::from_secs(2);
                    }
                },
                Err(Error::Cancelled) => return,
                Err(e) => match e.disposition() {
                    Disposition::Reauthorize => {
                        tracing::info!("playlist URL expired or unauthorized ({e}); re-resolving");
                        need_resolve = true;
                        wait = Duration::ZERO;
                    }
                    Disposition::Gone => {
                        tracing::info!("media playlist gone ({e}); checking whether the stream ended");
                        offline_since.get_or_insert_with(Instant::now);
                        need_resolve = true;
                        wait = Duration::from_secs(1);
                    }
                    Disposition::Retry | Disposition::RetryAfter(_) => {
                        self.notify_recovering(&mut recovering, &format!("network problem: {e}")).await;
                        wait = Duration::from_secs(3);
                    }
                    Disposition::Fatal => {
                        let _ = self.tx.send(PollEvent::Failed(e)).await;
                        return;
                    }
                },
            }
            let wait = wait.saturating_sub(started.elapsed()).clamp(
                if need_resolve { Duration::ZERO } else { MIN_INTERVAL.min(wait) },
                MAX_INTERVAL,
            );
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => return,
                () = self.reauth.notified() => need_resolve = true,
                () = tokio::time::sleep(wait) => {}
            }
        }
    }

    async fn notify_recovering(&self, recovering: &mut bool, why: &str) {
        tracing::warn!("{why}");
        if !*recovering {
            *recovering = true;
            let _ = self.tx.send(PollEvent::Recovering(why.to_owned())).await;
        }
    }

    async fn sleep(&self, d: Duration) -> bool {
        tokio::select! {
            () = self.cancel.cancelled() => false,
            () = tokio::time::sleep(d) => true,
        }
    }

    async fn reresolve(&mut self) -> crate::Result<()> {
        let resolved = self.resolver.resolve(&self.cancel).await?;
        let q = select_quality(&resolved.available_qualities, &self.quality)?;
        self.media_url = q.playlist_url.clone();
        self.headers = resolved.headers;
        let _ = self.tx.send(PollEvent::Headers(self.headers.clone())).await;
        if resolved.stream_id.is_some() && resolved.stream_id != self.stream_id {
            self.stream_id = resolved.stream_id.clone();
            let _ = self.tx.send(PollEvent::NewStream { stream_id: resolved.stream_id }).await;
        }
        tracing::info!(quality = %q.name, "stream re-resolved");
        Ok(())
    }
}
