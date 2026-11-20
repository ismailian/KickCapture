//! Media segment downloader: streams the HTTP body straight to a `.part`
//! file (bounded buffer, no whole-segment buffering), hashes on the fly,
//! validates, fsyncs and atomically renames to the final name.

pub mod retry;

use std::{
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::StreamExt;
use reqwest::header::{HeaderValue, RANGE};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio_util::sync::CancellationToken;
use url::Url;

use self::retry::RetryPolicy;
use crate::{
    Error, Result,
    error::{Disposition, RedactedUrl},
    hls::ByteRange,
    http::{HeaderMap, HttpClient},
    monitor::Metrics,
};

const WRITE_BUFFER: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    MpegTs,
    Fmp4Fragment,
    Fmp4Init,
    /// Packed audio or unknown: no structural validation.
    Other,
}

impl MediaKind {
    /// Cheap structural check on the first bytes of a payload.
    pub fn validate_head(self, head: &[u8]) -> Result<()> {
        match self {
            Self::MpegTs if head.first() != Some(&0x47) => {
                Err(Error::InvalidMedia("segment does not start with an MPEG-TS sync byte".into()))
            }
            Self::Fmp4Fragment | Self::Fmp4Init
                if head.len() < 8 || !head[4..8].iter().all(|b| b.is_ascii_alphanumeric()) =>
            {
                Err(Error::InvalidMedia("segment does not start with an ISO-BMFF box".into()))
            }
            _ => Ok(()),
        }
    }
}

pub struct DownloadRequest {
    pub url: Url,
    pub byte_range: Option<ByteRange>,
    pub dest: PathBuf,
    pub kind: MediaKind,
}

impl fmt::Debug for DownloadRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DownloadRequest")
            .field("url", &RedactedUrl::new(&self.url))
            .field("byte_range", &self.byte_range)
            .field("dest", &self.dest)
            .field("kind", &self.kind)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedFile {
    pub path: PathBuf,
    pub size: u64,
    /// BLAKE3, hex.
    pub checksum: String,
}

#[derive(Debug, Clone)]
pub struct SegmentDownloader {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    http: HttpClient,
    /// Replaced when the stream is re-resolved (providers may rotate them).
    headers: std::sync::RwLock<HeaderMap>,
    policy: RetryPolicy,
    max_bytes: u64,
    fsync: bool,
    metrics: Arc<Metrics>,
}

pub fn part_path(dest: &Path) -> PathBuf {
    let mut s: OsString = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

impl SegmentDownloader {
    pub fn new(
        http: HttpClient,
        headers: HeaderMap,
        policy: RetryPolicy,
        max_bytes: u64,
        fsync: bool,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner { http, headers: std::sync::RwLock::new(headers), policy, max_bytes, fsync, metrics }),
        }
    }

    /// Request context for all subsequent downloads.
    pub fn set_headers(&self, headers: HeaderMap) {
        *self.inner.headers.write().unwrap_or_else(|p| p.into_inner()) = headers;
    }

    /// Downloads with retries for transient errors. 403/404 are returned to
    /// the caller immediately: they need playlist-level decisions.
    pub async fn download(&self, req: &DownloadRequest, cancel: &CancellationToken) -> Result<DownloadedFile> {
        let metrics = &self.inner.metrics;
        self.inner
            .policy
            .run(
                cancel,
                |attempt| {
                    if attempt > 0 {
                        Metrics::add(&metrics.retries, 1);
                    }
                    self.attempt(req)
                },
                |e| matches!(e.disposition(), Disposition::Retry | Disposition::RetryAfter(_)),
            )
            .await
    }

    async fn attempt(&self, req: &DownloadRequest) -> Result<DownloadedFile> {
        let part = part_path(&req.dest);
        let result = self.attempt_inner(req, &part).await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&part).await;
        }
        result
    }

    async fn attempt_inner(&self, req: &DownloadRequest, part: &Path) -> Result<DownloadedFile> {
        let inner = &*self.inner;
        let mut headers = inner.headers.read().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(r) = req.byte_range {
            let v = HeaderValue::from_str(&r.header_value()).map_err(|_| Error::Playlist("bad byte range".into()))?;
            headers.insert(RANGE, v);
        }
        let resp = inner.http.send(&req.url, &headers).await?;
        let expected = resp.content_length();
        let too_large = || Error::TooLarge { url: RedactedUrl::new(&req.url), limit: inner.max_bytes };
        if expected.is_some_and(|l| l > inner.max_bytes) {
            return Err(too_large());
        }
        let disk_err = |what: &str, e: std::io::Error| {
            Metrics::add(&inner.metrics.disk_write_failures, 1);
            Error::io(format!("{what} {}", part.display()), e)
        };
        let file = tokio::fs::File::create(part).await.map_err(|e| disk_err("creating", e))?;
        let mut writer = BufWriter::with_capacity(WRITE_BUFFER, file);
        let mut hasher = blake3::Hasher::new();
        let mut size = 0u64;
        let mut head = [0u8; 8];
        let mut head_len = 0usize;
        let mut body = resp.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| Error::from_reqwest(e, &req.url))?;
            size += chunk.len() as u64;
            if size > inner.max_bytes {
                return Err(too_large());
            }
            if head_len < head.len() {
                let n = (head.len() - head_len).min(chunk.len());
                head[head_len..head_len + n].copy_from_slice(&chunk[..n]);
                head_len += n;
            }
            Metrics::add(&inner.metrics.network_bytes, chunk.len() as u64);
            hasher.update(&chunk);
            writer.write_all(&chunk).await.map_err(|e| disk_err("writing", e))?;
        }
        if let Some(exp) = expected.filter(|&e| e != size) {
            return Err(Error::InvalidMedia(format!("truncated body: {size} of {exp} bytes")));
        }
        if size == 0 {
            return Err(Error::InvalidMedia("empty segment".into()));
        }
        req.kind.validate_head(&head[..head_len])?;
        writer.flush().await.map_err(|e| disk_err("flushing", e))?;
        let file = writer.into_inner();
        if inner.fsync {
            file.sync_data().await.map_err(|e| disk_err("syncing", e))?;
        }
        drop(file);
        tokio::fs::rename(part, &req.dest).await.map_err(|e| disk_err("renaming", e))?;
        Ok(DownloadedFile { path: req.dest.clone(), size, checksum: hasher.finalize().to_hex().to_string() })
    }
}

/// BLAKE3 of a file on disk (used by recovery verification). Blocking.
pub fn hash_file(path: &Path) -> std::io::Result<(u64, String)> {
    let mut hasher = blake3::Hasher::new();
    let mut f = std::fs::File::open(path)?;
    let size = std::io::copy(&mut f, &mut hasher)?;
    Ok((size, hasher.finalize().to_hex().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_validation() {
        assert!(MediaKind::MpegTs.validate_head(&[0x47, 0, 0]).is_ok());
        assert!(MediaKind::MpegTs.validate_head(b"<html>").is_err());
        assert!(MediaKind::Fmp4Fragment.validate_head(b"\0\0\0\x18styp").is_ok());
        assert!(MediaKind::Fmp4Init.validate_head(b"\0\0\0\x18ft").is_err());
        assert!(MediaKind::Other.validate_head(b"").is_ok());
    }

    #[test]
    fn part_names() {
        assert_eq!(part_path(Path::new("a/000004.ts")), PathBuf::from("a/000004.ts.part"));
    }
}
