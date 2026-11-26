//! Live previews over their own low-quality connection to Kick. Kick's
//! playlists list the segments being encoded right now (`#EXT-X-PREFETCH`),
//! and those downloads stream as the video is produced, so feeding them to
//! FFmpeg in order gives a continuous picture about two seconds behind live.
//! FFmpeg decodes into small RGBA frames, which a playback clock shows at
//! real-time pace with a short buffer to absorb network jitter.

use std::{
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use eframe::egui;
use futures::StreamExt;
use kickcapture_core::{
    hls::parse_media_playlist,
    http::HttpClient,
    kick::KickResolver,
    resolver::{ResolvedStream, StreamResolver},
    stream::StreamQuality,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::ChildStdin,
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::lock;

pub const WIDTH: usize = 480;
pub const HEIGHT: usize = 270;
/// Kick's low renditions are 30 fps; showing all of them keeps motion smooth.
const FPS: u32 = 30;

/// One decoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    pub rgba: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct Preview {
    frame: Mutex<Option<Arc<Frame>>>,
    generation: AtomicU64,
    stop: CancellationToken,
    pub status: Mutex<PreviewStatus>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PreviewStatus {
    /// Connecting to the stream.
    #[default]
    Waiting,
    Playing,
    Unavailable(String),
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Preview {
    /// Starts a preview of `channel`'s live stream.
    pub fn start(rt: &tokio::runtime::Runtime, http: HttpClient, channel: String, ffmpeg: PathBuf, ctx: egui::Context) -> Arc<Self> {
        let p = Arc::new(Self::default());
        let weak = Arc::downgrade(&p);
        let stop = p.stop.clone();
        rt.spawn(run(weak, http, channel, ffmpeg, ctx, stop));
        p
    }

    /// The latest frame, if newer than `seen` (a generation number).
    pub fn frame_since(&self, seen: u64) -> Option<(u64, Arc<Frame>)> {
        let g = self.generation.load(Ordering::Acquire);
        if g == seen {
            return None;
        }
        lock(&self.frame).clone().map(|f| (g, f))
    }
}

/// Keeps a preview playing until it is dropped: every failure (network,
/// expired URLs, FFmpeg) just reconnects after a short pause.
async fn run(preview: Weak<Preview>, http: HttpClient, channel: String, ffmpeg: PathBuf, ctx: egui::Context, stop: CancellationToken) {
    let resolver = KickResolver::new(http.clone(), channel);
    while !stop.is_cancelled() {
        let err = match play(&preview, &http, &resolver, &ffmpeg, &ctx, &stop).await {
            Ok(()) => {
                // Fell behind or the stream restarted: start fresh at the live edge.
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            Err(e) => e,
        };
        let Some(p) = preview.upgrade() else { return };
        tracing::debug!(error = %err, "preview reconnecting");
        let fatal = err.starts_with("cannot start FFmpeg");
        if fatal || lock(&p.status).clone() != PreviewStatus::Playing {
            *lock(&p.status) = PreviewStatus::Unavailable(err);
            ctx.request_repaint();
        }
        drop(p);
        let pause = if fatal { Duration::from_secs(30) } else { Duration::from_secs(2) };
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(pause) => {}
        }
    }
}

/// One playback session: a fresh FFmpeg and clock, fed from the live edge.
async fn play(
    preview: &Weak<Preview>,
    http: &HttpClient,
    resolver: &KickResolver,
    ffmpeg: &PathBuf,
    ctx: &egui::Context,
    stop: &CancellationToken,
) -> Result<(), String> {
    let stream = resolver.resolve(stop).await.map_err(|e| e.to_string())?;
    let quality = pick_quality(&stream.available_qualities).ok_or("the stream has no video")?;

    let vf = format!(
        "fps={FPS},scale={WIDTH}:{HEIGHT}:force_original_aspect_ratio=decrease:flags=fast_bilinear,pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2"
    );
    // No `-re`: the input already arrives at live pace, and the clock below
    // paces the output. Short probing so the first frame isn't held back.
    let mut cmd = tokio::process::Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-probesize", "256000", "-analyzeduration", "500000"])
        .args(["-fflags", "+discardcorrupt+nobuffer", "-flags", "low_delay", "-f", "mpegts", "-i", "pipe:0"])
        .args(["-an", "-sn", "-dn", "-vf", &vf, "-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // No console window flashing up for FFmpeg.
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("cannot start FFmpeg ({e}); set its path in Settings"))?;
    let stdin = child.stdin.take().ok_or("no FFmpeg input")?;
    let mut stdout = child.stdout.take().ok_or("no FFmpeg output")?;

    let session = stop.child_token();
    let feeder = {
        let (http, url, session) = (http.clone(), quality.playlist_url.clone(), session.clone());
        tokio::spawn(async move {
            let r = feed(&http, &url, &stream, stdin, &session).await;
            session.cancel();
            r
        })
    };

    let mut buf = vec![0u8; WIDTH * HEIGHT * 4];
    let mut clock = Clock::default();
    loop {
        let read = tokio::select! {
            () = session.cancelled() => break,
            r = stdout.read_exact(&mut buf) => r,
        };
        if read.is_err() {
            break;
        }
        let due = clock.due(Instant::now());
        tokio::select! {
            () = session.cancelled() => break,
            () = tokio::time::sleep_until(due) => {}
        }
        let Some(p) = preview.upgrade() else { break };
        *lock(&p.frame) = Some(Arc::new(Frame { rgba: buf.clone() }));
        p.generation.fetch_add(1, Ordering::Release);
        {
            let mut st = lock(&p.status);
            if *st != PreviewStatus::Playing {
                *st = PreviewStatus::Playing;
            }
        }
        drop(p);
        ctx.request_repaint();
    }
    session.cancel();
    let _ = child.kill().await;
    match feeder.await {
        Ok(r) => r,
        Err(_) => Ok(()),
    }
}

/// The smallest rendition that still fills the preview (360p on Kick).
fn pick_quality(qualities: &[StreamQuality]) -> Option<&StreamQuality> {
    let video = || qualities.iter().filter(|q| q.has_video());
    video()
        .filter(|q| q.height.is_some_and(|h| h as usize >= HEIGHT))
        .min_by_key(|q| q.height)
        .or_else(|| video().max_by_key(|q| q.height))
}

/// More complete segments than this between us and the live edge means the
/// preview fell behind: restart at the edge instead of staying late.
const MAX_BEHIND: u64 = 2;

/// Streams the playlist's segments into FFmpeg in order, starting at the
/// segment being encoded now. Returns `Ok` to ask for a fresh session (fell
/// behind, or a discontinuity that would confuse the decoder's timeline).
async fn feed(http: &HttpClient, playlist: &Url, stream: &ResolvedStream, mut stdin: ChildStdin, stop: &CancellationToken) -> Result<(), String> {
    let headers = &stream.headers;
    let mut next: Option<u64> = None;
    while !stop.is_cancelled() {
        let (text, base) = http.fetch_text(playlist, headers).await.map_err(|e| e.to_string())?;
        let pl = parse_media_playlist(&text, &base).map_err(|e| e.to_string())?;
        if pl.end_list {
            return Err("the stream ended".into());
        }
        // (sequence, url, starts a discontinuity), oldest first.
        let items: Vec<(u64, &Url, bool)> = pl
            .segments
            .iter()
            .map(|s| (s.sequence, &s.uri, s.discontinuity))
            .chain(pl.prefetch.iter().map(|h| (h.predicted_sequence, &h.uri, h.discontinuity)))
            .collect();
        // The live edge: the first segment still being encoded, else the newest one.
        let edge = pl.prefetch.first().map(|h| h.predicted_sequence).or(pl.last_sequence()).ok_or("empty playlist")?;
        let from = match next {
            None => edge,
            Some(n) if edge > n + MAX_BEHIND => return Ok(()),
            Some(n) => n,
        };
        let mut fed = false;
        for &(seq, url, disc) in items.iter().filter(|i| i.0 >= from) {
            if disc && next.is_some() {
                return Ok(());
            }
            let resp = http.send(url, headers).await.map_err(|e| e.to_string())?;
            let mut body = resp.bytes_stream();
            while let Some(chunk) = tokio::select! {
                () = stop.cancelled() => return Ok(()),
                c = body.next() => c,
            } {
                let chunk = chunk.map_err(|e| e.to_string())?;
                stdin.write_all(&chunk).await.map_err(|_| "FFmpeg stopped".to_string())?;
            }
            next = Some(seq + 1);
            fed = true;
        }
        if !fed {
            // Nothing new yet (the playlist lags the prefetch hints a little).
            tokio::select! {
                () = stop.cancelled() => return Ok(()),
                () = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
        }
    }
    Ok(())
}

/// Head start before the first frame shows, to absorb network jitter;
/// grows by itself when a frame is late.
const START_BUFFER: Duration = Duration::from_millis(1000);
/// Extra buffer added at each stall.
const REBUFFER: Duration = Duration::from_millis(500);

/// The playback clock: when each decoded frame should be shown (the `fps`
/// filter makes FFmpeg's output constant-rate, so frame `n` sits at `n / FPS`).
#[derive(Debug, Default)]
struct Clock {
    /// When frame 0 is shown.
    start: Option<Instant>,
    frames: u32,
}

impl Clock {
    /// When to show the frame decoded at `now`.
    fn due(&mut self, now: Instant) -> Instant {
        let frame = Duration::from_secs(1) / FPS;
        let start = self.start.get_or_insert(now + START_BUFFER);
        let mut due = *start + frame * self.frames;
        if now > due {
            // Late (data came late): pause briefly and keep a bigger buffer
            // from now on, so the same delay won't stall again.
            *start += now - due + REBUFFER;
            due = now + REBUFFER;
        }
        self.frames += 1;
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_buffers_paces_and_rebuffers() {
        let t = Instant::now();
        let f = Duration::from_secs(1) / FPS;
        let mut c = Clock::default();
        // A burst of frames: first after the head start, then one frame apart.
        assert_eq!(c.due(t), t + START_BUFFER);
        assert_eq!(c.due(t), t + START_BUFFER + f);
        // The next frame arrives 1 s after it was due: short pause, schedule moves.
        let late = t + START_BUFFER + f * 2 + Duration::from_secs(1);
        assert_eq!(c.due(late), late + REBUFFER);
        assert_eq!(c.due(late), late + REBUFFER + f);
    }

    /// Plays a live channel and reports how evenly the preview's frames come
    /// out. `KC_LIVE_CHANNEL=<slug> cargo test -p kickcapture-gui live_preview -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a live Kick channel"]
    fn live_preview_is_smooth() {
        let channel = std::env::var("KC_LIVE_CHANNEL").expect("KC_LIVE_CHANNEL");
        let secs: u64 = std::env::var("KC_LIVE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(40);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let http = HttpClient::new(&kickcapture_core::config::Settings::default().network).unwrap();
        let preview = Preview::start(&rt, http, channel, "ffmpeg".into(), egui::Context::default());

        let (mut seen, mut times) = (0, Vec::new());
        let end = std::time::Instant::now() + Duration::from_secs(secs);
        while std::time::Instant::now() < end {
            if let Some((g, _)) = preview.frame_since(seen) {
                seen = g;
                times.push(std::time::Instant::now());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(times.len() > 10, "no frames: {:?}", lock(&preview.status));
        // Skip the first 5 s (the clock is still settling).
        let start = times[0] + Duration::from_secs(5);
        let gaps: Vec<f64> = times.windows(2).filter(|w| w[0] > start).map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0).collect();
        let span = (*times.last().unwrap() - start).as_secs_f64();
        let stalls = gaps.iter().filter(|&&g| g > 250.0).count();
        let max = gaps.iter().cloned().fold(0.0, f64::max);
        println!("frames {} in {span:.1}s ({:.1} fps), max gap {max:.0} ms, stalls>250ms {stalls}", gaps.len(), gaps.len() as f64 / span);
        assert_eq!(stalls, 0, "preview stalled");
    }
}
