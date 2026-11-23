//! Live previews from the data the recorder already has: each recorded
//! segment (from the recorder's segment tap, no second connection to Kick)
//! is piped into an FFmpeg process that decodes it at real-time pace
//! (`-re`), scaled down, and hands back raw RGBA frames.

use std::{
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use eframe::egui;
use kickcapture_core::{hls::MediaType, recorder::SegmentTap};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::broadcast::error::RecvError,
};
use tokio_util::sync::CancellationToken;

use super::lock;

pub const WIDTH: usize = 480;
pub const HEIGHT: usize = 270;
const FPS: u32 = 12;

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
    /// Waiting for the first recorded segment.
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
    /// Starts a preview of the recording behind `tap`.
    pub fn start(rt: &tokio::runtime::Runtime, tap: &SegmentTap, ffmpeg: PathBuf, ctx: egui::Context) -> Arc<Self> {
        let p = Arc::new(Self::default());
        let segments = tap.subscribe();
        let weak = Arc::downgrade(&p);
        let stop = p.stop.clone();
        rt.spawn(async move {
            if let Err(e) = run(weak.clone(), segments, ffmpeg, ctx.clone(), stop).await
                && let Some(p) = weak.upgrade()
            {
                *lock(&p.status) = PreviewStatus::Unavailable(e);
                ctx.request_repaint();
            }
        });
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

async fn run(
    preview: std::sync::Weak<Preview>,
    mut segments: tokio::sync::broadcast::Receiver<Arc<kickcapture_core::recorder::MediaSegment>>,
    ffmpeg: PathBuf,
    ctx: egui::Context,
    stop: CancellationToken,
) -> Result<(), String> {
    // Wait for the first segment before starting FFmpeg.
    let first = tokio::select! {
        () = stop.cancelled() => return Ok(()),
        s = recv(&mut segments) => match s { Some(s) => s, None => return Ok(()) },
    };
    if first.media_type != MediaType::Mpegts {
        return Err("previews need an MPEG-TS stream".into());
    }
    let vf = format!(
        "fps={FPS},scale={WIDTH}:{HEIGHT}:force_original_aspect_ratio=decrease:flags=fast_bilinear,pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2"
    );
    let mut cmd = tokio::process::Command::new(&ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-hwaccel", "auto", "-re", "-readrate_initial_burst", "20", "-readrate_catchup", "1.5", "-fflags", "+discardcorrupt", "-f", "mpegts"])
        .args(["-i", "pipe:0", "-an", "-sn", "-dn", "-vf", &vf, "-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"])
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
    let mut stdin = child.stdin.take().ok_or("no FFmpeg input")?;
    let mut stdout = child.stdout.take().ok_or("no FFmpeg output")?;

    let writer_stop = stop.clone();
    let writer = tokio::spawn(async move {
        if stdin.write_all(&first.data).await.is_err() {
            return;
        }
        loop {
            let s = tokio::select! {
                () = writer_stop.cancelled() => return,
                s = recv(&mut segments) => s,
            };
            match s {
                Some(s) => {
                    if stdin.write_all(&s.data).await.is_err() {
                        return;
                    }
                }
                None => return, // the recording ended
            }
        }
    });

    let mut buf = vec![0u8; WIDTH * HEIGHT * 4];
    loop {
        let read = tokio::select! {
            () = stop.cancelled() => break,
            r = stdout.read_exact(&mut buf) => r,
        };
        if read.is_err() {
            break;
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
    writer.abort();
    let _ = child.kill().await;
    Ok(())
}

/// The next segment; a slow preview skips what it missed.
async fn recv(
    rx: &mut tokio::sync::broadcast::Receiver<Arc<kickcapture_core::recorder::MediaSegment>>,
) -> Option<Arc<kickcapture_core::recorder::MediaSegment>> {
    loop {
        match rx.recv().await {
            Ok(s) => return Some(s),
            Err(RecvError::Lagged(n)) => tracing::debug!(skipped = n, "preview fell behind"),
            Err(RecvError::Closed) => return None,
        }
    }
}
