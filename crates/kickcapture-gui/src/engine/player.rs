//! The clip player in the studio: video frames from FFmpeg (scaled down,
//! raw RGBA) and the sound through the system's audio output. The sound's
//! position is the clock the picture follows; without an audio device the
//! wall clock is used.

use std::{
    io::Read,
    num::NonZero,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    time::Instant,
};

use super::lock;

const FPS: f64 = 30.0;

pub struct VideoFrame {
    pub pts: f64,
    pub rgba: Vec<u8>,
}

/// Audio output kept for the app's lifetime (opening it is slow).
pub struct AudioOut {
    sink: rodio::MixerDeviceSink,
}

impl AudioOut {
    pub fn open() -> Option<Self> {
        match rodio::DeviceSinkBuilder::open_default_sink() {
            Ok(mut sink) => {
                sink.log_on_drop(false);
                Some(Self { sink })
            }
            Err(e) => {
                tracing::warn!(error = %e, "no audio output; clips play without sound");
                None
            }
        }
    }
}

pub struct ClipPlayer {
    pub file: PathBuf,
    pub duration: f64,
    pub size: (usize, usize),
    ffmpeg: PathBuf,
    frames: Option<Receiver<VideoFrame>>,
    stop: Arc<AtomicBool>,
    player: Option<Arc<rodio::Player>>,
    /// 0: sound loading, 1: sound playing (its clock leads), 2: no sound.
    audio_state: Arc<AtomicU8>,
    /// Where the current run started (seconds into the clip).
    offset: f64,
    /// Wall-clock fallback when there is no audio.
    started: Option<Instant>,
    paused_at: Option<f64>,
    pub current: Option<VideoFrame>,
    /// A new frame to upload.
    pub fresh: bool,
    pub error: Arc<Mutex<Option<String>>>,
}

impl Drop for ClipPlayer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(p) = &self.player {
            p.stop();
        }
    }
}

impl ClipPlayer {
    /// A player for `file` (`duration` seconds); `vertical` picks the frame size.
    pub fn new(ffmpeg: PathBuf, file: &Path, duration: f64, vertical: bool) -> Self {
        Self {
            file: file.to_path_buf(),
            duration,
            // The studio's player fills most of its window: decode near that size.
            size: if vertical { (608, 1080) } else { (1280, 720) },
            ffmpeg,
            frames: None,
            stop: Arc::new(AtomicBool::new(false)),
            player: None,
            audio_state: Arc::new(AtomicU8::new(2)),
            offset: 0.0,
            started: None,
            paused_at: Some(0.0),
            current: None,
            fresh: false,
            error: Arc::default(),
        }
    }

    pub fn is_playing(&self) -> bool {
        self.paused_at.is_none()
    }

    /// Seconds into the clip.
    pub fn position(&self) -> f64 {
        if let Some(p) = self.paused_at {
            return p;
        }
        let t = match (self.audio_state.load(Ordering::Relaxed), &self.player, self.started) {
            (1, Some(p), _) => self.offset + p.get_pos().as_secs_f64(),
            (0, _, _) => self.offset,
            (_, _, Some(s)) => self.offset + s.elapsed().as_secs_f64(),
            _ => self.offset,
        };
        t.min(self.duration)
    }

    /// Plays from `at` seconds.
    pub fn play_from(&mut self, at: f64, audio: Option<&AudioOut>) {
        self.halt();
        let at = at.clamp(0.0, (self.duration - 0.05).max(0.0));
        self.offset = at;
        self.stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = sync_channel::<VideoFrame>((FPS as usize) * 2);
        self.frames = Some(rx);
        spawn_video(self.ffmpeg.clone(), self.file.clone(), at, self.size, tx, Arc::clone(&self.stop), Arc::clone(&self.error));
        self.audio_state = Arc::new(AtomicU8::new(if audio.is_some() { 0 } else { 2 }));
        self.player = audio.map(|a| {
            let p = Arc::new(rodio::Player::connect_new(a.sink.mixer()));
            p.pause();
            spawn_audio(self.ffmpeg.clone(), self.file.clone(), at, Arc::clone(&p), Arc::clone(&self.stop), Arc::clone(&self.audio_state));
            p
        });
        self.started = Some(Instant::now());
        self.paused_at = None;
    }

    /// While paused: shows the frame at `at` (the first frame of a new
    /// clip, or where the seek bar was dropped) without playing.
    pub fn show_at(&mut self, at: f64) {
        self.halt();
        let at = at.clamp(0.0, (self.duration - 0.05).max(0.0));
        self.stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = sync_channel::<VideoFrame>(1);
        self.frames = Some(rx);
        spawn_video(self.ffmpeg.clone(), self.file.clone(), at, self.size, tx, Arc::clone(&self.stop), Arc::clone(&self.error));
        self.paused_at = Some(at);
    }

    /// A still frame is on its way (keep repainting).
    pub fn waiting(&self) -> bool {
        self.paused_at.is_some() && self.frames.is_some()
    }

    pub fn pause(&mut self) {
        let at = self.position();
        self.halt();
        self.paused_at = Some(at);
    }

    pub fn toggle(&mut self, audio: Option<&AudioOut>) {
        if self.is_playing() {
            self.pause();
        } else {
            let at = self.paused_at.unwrap_or(0.0);
            let at = if at >= self.duration - 0.1 { 0.0 } else { at };
            self.play_from(at, audio);
        }
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(p) = self.player.take() {
            p.stop();
        }
        self.frames = None;
    }

    /// Advances to the frame for the current time. Call every UI frame.
    pub fn tick(&mut self) {
        if self.paused_at.is_some() {
            // A still frame from `show_at`: take one, then stop decoding.
            if let Some(f) = self.frames.as_ref().and_then(|rx| rx.try_recv().ok()) {
                self.current = Some(f);
                self.fresh = true;
                self.halt();
            }
            return;
        }
        let t = self.position();
        if let Some(rx) = &self.frames {
            while let Ok(f) = rx.try_recv() {
                let done = f.pts + 1.0 / FPS > t;
                self.current = Some(f);
                self.fresh = true;
                if done {
                    break;
                }
            }
        }
        if t >= self.duration - 0.05 {
            self.halt();
            self.paused_at = Some(self.duration);
        }
    }
}

fn command(ffmpeg: &Path) -> Command {
    let mut c = Command::new(ffmpeg);
    c.stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

fn spawn_video(
    ffmpeg: PathBuf,
    file: PathBuf,
    at: f64,
    (w, h): (usize, usize),
    tx: SyncSender<VideoFrame>,
    stop: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
) {
    std::thread::Builder::new()
        .name("clip-video".into())
        .spawn(move || {
            let vf = format!("fps={FPS},scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2");
            let child = command(&ffmpeg)
                .args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{at:.3}"), "-i"])
                .arg(&file)
                .args(["-an", "-sn", "-vf", &vf, "-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"])
                .spawn();
            let mut child = match child {
                Ok(c) => c,
                Err(e) => {
                    *lock(&error) = Some(format!("cannot start FFmpeg: {e}"));
                    return;
                }
            };
            let Some(mut out) = child.stdout.take() else { return };
            let mut i = 0u64;
            loop {
                let mut buf = vec![0u8; w * h * 4];
                if stop.load(Ordering::Relaxed) || out.read_exact(&mut buf).is_err() {
                    break;
                }
                let frame = VideoFrame { pts: at + i as f64 / FPS, rgba: buf };
                i += 1;
                // Blocks while the player is ahead (backpressure).
                if tx.send(frame).is_err() {
                    break;
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        })
        .ok();
}

fn spawn_audio(ffmpeg: PathBuf, file: PathBuf, at: f64, player: Arc<rodio::Player>, stop: Arc<AtomicBool>, state: Arc<AtomicU8>) {
    std::thread::Builder::new()
        .name("clip-audio".into())
        .spawn(move || {
            let out = command(&ffmpeg)
                .args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{at:.3}"), "-i"])
                .arg(&file)
                .args(["-vn", "-sn", "-ac", "2", "-ar", "48000", "-f", "f32le", "pipe:1"])
                .output();
            let Ok(out) = out else {
                state.store(2, Ordering::Relaxed);
                return;
            };
            if out.stdout.is_empty() {
                // No sound track: the picture runs on the wall clock.
                state.store(2, Ordering::Relaxed);
                return;
            }
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let samples: Vec<f32> = out.stdout.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            let (Some(ch), Some(rate)) = (NonZero::new(2u16), NonZero::new(48_000u32)) else { return };
            player.append(rodio::buffer::SamplesBuffer::new(ch, rate, samples.into_iter().map(|s| s as rodio::Sample).collect::<Vec<_>>()));
            if !stop.load(Ordering::Relaxed) {
                player.play();
                state.store(1, Ordering::Relaxed);
            }
        })
        .ok();
}
