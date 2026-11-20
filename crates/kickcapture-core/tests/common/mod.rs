//! Minimal local HLS origin that simulates a live stream with fault
//! injection. No external network access is needed for the test suite.

#![allow(dead_code)]

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use kickcapture_core::config::Settings;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

/// Transport-level misbehaviour, applied before the normal response.
#[derive(Debug, Clone, Copy)]
pub enum NetFault {
    /// No fault for this request (spaces faults out over time).
    Pass,
    /// Close the connection without sending anything.
    Reset,
    /// Announce the full length but send only half the body, then close.
    Truncate,
    /// Wait this long before responding (exceeds the client timeout).
    Stall(Duration),
    /// `200 OK` with an HTML error page instead of media.
    Html,
    /// `200 OK` with bytes that are not a playlist.
    Garbage,
}

pub struct Resp {
    pub status: u16,
    pub body: Vec<u8>,
    pub headers: Vec<(&'static str, String)>,
}

impl Resp {
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self { status: 200, body: body.into(), headers: Vec::new() }
    }
    pub fn status(status: u16) -> Self {
        Self { status, body: Vec::new(), headers: Vec::new() }
    }
}

/// Simulated live stream: one new segment every `seg_ms`.
pub struct Live {
    start: Instant,
    pub seg_ms: u64,
    /// Number of segments visible in the sliding window.
    pub window: u64,
    pub total: u64,
    pub first_seq: u64,
    /// Number of `#EXT-X-PREFETCH` hints after the last segment.
    pub prefetch: u64,
    pub hits: Mutex<HashMap<String, u32>>,
    /// seq -> statuses returned on successive requests before succeeding.
    pub faults: Mutex<HashMap<u64, Vec<u16>>>,
    /// Segments that always 404.
    pub gone: Mutex<Vec<u64>>,
    /// Current playback token generation; stale media URLs get 403.
    pub generation: AtomicU32,
    /// path -> transport faults applied to successive requests.
    pub net_faults: Mutex<HashMap<String, Vec<NetFault>>>,
}

impl Live {
    pub fn new(seg_ms: u64, window: u64, total: u64) -> Self {
        Self {
            start: Instant::now(),
            seg_ms,
            window,
            total,
            first_seq: 1000,
            prefetch: 0,
            hits: Mutex::default(),
            faults: Mutex::default(),
            gone: Mutex::default(),
            generation: AtomicU32::new(1),
            net_faults: Mutex::default(),
        }
    }

    /// Published segment count (starts with 3 available).
    fn head(&self) -> u64 {
        let produced = 3 + self.start.elapsed().as_millis() as u64 / self.seg_ms;
        produced.min(self.total)
    }

    pub fn segment_bytes(seq: u64) -> Vec<u8> {
        let mut v = Vec::with_capacity(188 * 20);
        for i in 0..20u64 {
            let mut p = [((seq + i) % 251) as u8; 188];
            p[0] = 0x47;
            p[1] = 0x01;
            p[2] = 0x00;
            p[3] = 0x10 | (i % 16) as u8;
            v.extend_from_slice(&p);
        }
        v
    }

    pub fn expected_recording(&self, seqs: impl IntoIterator<Item = u64>) -> Vec<u8> {
        seqs.into_iter().flat_map(Self::segment_bytes).collect()
    }

    pub fn hits(&self, path: &str) -> u32 {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }

    pub fn segment_hits(&self, seq: u64) -> u32 {
        self.hits(&format!("/seg{seq}.ts"))
    }

    fn master(&self) -> String {
        let g = self.generation.load(Ordering::SeqCst);
        format!(
            "#EXTM3U\n\
             #EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"720p60\",NAME=\"720p60\",AUTOSELECT=YES\n\
             #EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1280x720,FRAME-RATE=60.000,VIDEO=\"720p60\",CODECS=\"avc1.4D401F,mp4a.40.2\"\n\
             media.m3u8?gen={g}\n\
             #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,FRAME-RATE=30.000,CODECS=\"avc1.4D401F,mp4a.40.2\"\n\
             low.m3u8?gen={g}\n"
        )
    }

    fn media(&self) -> String {
        let head = self.head();
        let lo = head.saturating_sub(self.window);
        let mut s = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{:.3}\n#EXT-X-MEDIA-SEQUENCE:{}\n",
            self.seg_ms as f64 / 1000.0,
            self.first_seq + lo
        );
        for i in lo..head {
            s.push_str(&format!("#EXTINF:{:.3},\nseg{}.ts\n", self.seg_ms as f64 / 1000.0, self.first_seq + i));
        }
        if head >= self.total {
            s.push_str("#EXT-X-ENDLIST\n");
        } else {
            for i in head..(head + self.prefetch).min(self.total) {
                s.push_str(&format!("#EXT-X-PREFETCH:seg{}.ts\n", self.first_seq + i));
            }
        }
        s
    }

    /// Queues transport faults for successive requests to `path`.
    pub fn net_fault(&self, path: &str, faults: &[NetFault]) {
        self.net_faults.lock().unwrap().entry(path.to_owned()).or_default().extend_from_slice(faults);
    }

    fn take_net_fault(&self, target: &str) -> Option<NetFault> {
        let path = target.split_once('?').map_or(target, |(p, _)| p);
        let mut map = self.net_faults.lock().unwrap();
        let list = map.get_mut(path)?;
        (!list.is_empty()).then(|| list.remove(0))
    }

    pub fn handle(&self, target: &str) -> Resp {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let n = {
            let mut h = self.hits.lock().unwrap();
            let c = h.entry(path.to_owned()).or_default();
            *c += 1;
            *c
        };
        match path {
            "/master.m3u8" => Resp::ok(self.master()),
            "/media.m3u8" | "/low.m3u8" => {
                let g = self.generation.load(Ordering::SeqCst);
                if query != format!("gen={g}") {
                    return Resp::status(403);
                }
                Resp::ok(self.media())
            }
            p if p.starts_with("/seg") && p.ends_with(".ts") => {
                let seq: u64 = p[4..p.len() - 3].parse().unwrap();
                if seq >= self.first_seq + self.head() + self.prefetch {
                    return Resp::status(404);
                }
                if self.gone.lock().unwrap().contains(&seq) {
                    return Resp::status(404);
                }
                if let Some(f) = self.faults.lock().unwrap().get_mut(&seq)
                    && (n as usize) <= f.len()
                {
                    let mut r = Resp::status(f[n as usize - 1]);
                    if r.status == 429 {
                        r.headers.push(("Retry-After", "1".into()));
                    }
                    return r;
                }
                Resp::ok(Self::segment_bytes(seq))
            }
            _ => Resp::status(404),
        }
    }
}

/// Serves `live` over HTTP/1.1 on an ephemeral localhost port.
pub async fn serve(live: Arc<Live>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let live = Arc::clone(&live);
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(1024);
                let mut tmp = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    }
                }
                let req = String::from_utf8_lossy(&buf);
                let target = req.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let fault = live.take_net_fault(&target);
                let mut r = live.handle(&target);
                let mut send_len = r.body.len();
                match fault {
                    None | Some(NetFault::Pass) => {}
                    Some(NetFault::Reset) => return,
                    Some(NetFault::Stall(d)) => tokio::time::sleep(d).await,
                    Some(NetFault::Truncate) => send_len /= 2,
                    Some(NetFault::Html) => {
                        r = Resp::ok(&b"<html><body>502 Bad Gateway</body></html>"[..]);
                        send_len = r.body.len();
                    }
                    Some(NetFault::Garbage) => {
                        r = Resp::ok(vec![0xFFu8; 64]);
                        send_len = r.body.len();
                    }
                }
                let mut head = format!(
                    "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    r.status,
                    r.body.len()
                );
                for (k, v) in &r.headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&r.body[..send_len]).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    addr
}

pub fn test_settings(out: &Path) -> Settings {
    let mut s = Settings::default();
    s.general.output_directory = out.to_path_buf();
    s.network.allow_insecure_http = true;
    s.network.initial_retry_delay_ms = 50;
    s.network.max_retry_delay_seconds = 1;
    s.network.request_timeout_seconds = 10;
    s.recording.missing_recovery_window_seconds = 1;
    s.recording.offline_grace_seconds = 3;
    s.recording.shutdown_grace_seconds = 5;
    s.storage.fsync_segments = false;
    s
}

pub const TEST_TIMEOUT: Duration = Duration::from_secs(60);
