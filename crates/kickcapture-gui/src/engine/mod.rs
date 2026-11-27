//! The app's engine: everything that runs in the background, on a tokio
//! runtime owned by the app, next to (never on) the UI thread.
//!
//! The UI reads small shared states (`Arc<Mutex<..>>`, locked for a moment
//! per frame) and calls methods here that start background tasks. Tasks
//! update the states and ask for a repaint; the UI never waits on I/O.
//!
//! ```text
//! channels  saved channels and their live status (polled)
//! slots     the six recording slots (manual, watched or resumed recordings)
//! watch     watch loops per channel (from kickcapture-pipeline)
//! preview   live previews: recorded segments -> FFmpeg -> small frames
//! library   finished recordings on disk, their clips and pipeline state
//! jobs      long work: inspect, recover, clip pipeline, render, publish
//! youtube   sign-in and uploads
//! ```

pub mod channels;
pub mod chat;
pub mod jobs;
pub mod library;
pub mod player;
pub mod preview;
pub mod slots;
pub mod youtube;

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, RwLock},
};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use eframe::egui;
use kickcapture_core::{config::Settings, http::HttpClient};

pub use channels::{ChannelEntry, ChannelStatus};
pub use jobs::{Job, JobState};
pub use library::{LibraryEntry, LibraryState};
pub use slots::{Slot, SlotSource, SlotState};

/// At most this many recordings at once.
pub const MAX_SLOTS: usize = 6;

/// Locks a mutex, recovering from a poisoned one (a panicked task must not
/// take the UI down).
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A line in the FEED tab.
#[derive(Debug, Clone)]
pub struct FeedItem {
    pub at: DateTime<Local>,
    pub kind: FeedKind,
    pub channel: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedKind {
    Live,
    Offline,
    Recording,
    Finished,
    Failed,
    Job,
    Info,
}

pub struct Engine {
    pub rt: tokio::runtime::Runtime,
    ctx: egui::Context,
    settings: RwLock<Arc<Settings>>,
    pub config_path: PathBuf,
    http: RwLock<HttpClient>,
    pub channels: Arc<Mutex<Vec<ChannelEntry>>>,
    pub slots: Arc<Mutex<Vec<Slot>>>,
    pub watchers: Arc<Mutex<Vec<slots::Watcher>>>,
    pub jobs: Arc<Mutex<Vec<Job>>>,
    pub library: Arc<Mutex<LibraryState>>,
    pub feed: Arc<Mutex<VecDeque<FeedItem>>>,
    pub youtube: Arc<Mutex<youtube::YoutubeState>>,
    pub chat: Arc<Mutex<chat::ChatState>>,
    /// Follow live chats for the CHAT pane.
    pub chat_enabled: std::sync::atomic::AtomicBool,
    next_id: std::sync::atomic::AtomicU64,
    /// Cancels every background task on exit.
    pub shutdown: tokio_util::sync::CancellationToken,
    /// The configuration file's time when last read or written: the other
    /// app (capture or studio) may change it.
    config_mtime: Mutex<Option<std::time::SystemTime>>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").field("config_path", &self.config_path).finish_non_exhaustive()
    }
}

impl Engine {
    /// Starts the runtime and loads the configuration and channel list.
    /// The studio (`live: false`) neither polls channels, follows chats nor
    /// starts watches: the capture app does.
    pub fn start(ctx: egui::Context, live: bool) -> Result<Arc<Self>> {
        // Same override as the command line tool: KICKCAPTURE_CONFIG.
        let config_path = std::env::var_os("KICKCAPTURE_CONFIG")
            .map(PathBuf::from)
            .or_else(Settings::default_path)
            .context("no configuration directory on this system")?;
        let settings = match Settings::load(config_path.is_file().then_some(config_path.as_path())) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(error = %e, "the configuration file is invalid; using defaults until it is fixed");
                Settings::default()
            }
        };
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("kickcapture-engine")
            .worker_threads(std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8)))
            .build()
            .context("starting the background runtime")?;
        let http = HttpClient::new(&settings.network)?;
        let engine = Arc::new(Self {
            rt,
            ctx,
            settings: RwLock::new(Arc::new(settings)),
            channels: Arc::new(Mutex::new(channels::load(&config_path))),
            config_path,
            http: RwLock::new(http),
            slots: Arc::default(),
            watchers: Arc::default(),
            jobs: Arc::default(),
            library: Arc::default(),
            feed: Arc::default(),
            youtube: Arc::default(),
            chat: Arc::default(),
            chat_enabled: std::sync::atomic::AtomicBool::new(true),
            next_id: std::sync::atomic::AtomicU64::new(1),
            shutdown: tokio_util::sync::CancellationToken::new(),
            config_mtime: Mutex::new(None),
        });
        *lock(&engine.config_mtime) = config_mtime(&engine.config_path);
        engine.rescan_library();
        youtube::refresh_status(&engine);
        if !live {
            return Ok(engine);
        }
        channels::start_polling(&engine);
        chat::start_manager(&engine);
        // Watches that were on when the app closed start again.
        let to_watch: Vec<String> = lock(&engine.channels).iter().filter(|c| c.watch).map(|c| c.name.clone()).collect();
        for name in to_watch {
            engine.start_watch(&name);
        }
        Ok(engine)
    }

    pub fn settings(&self) -> Arc<Settings> {
        Arc::clone(&self.settings.read().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn http(&self) -> HttpClient {
        self.http.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Validates and saves new settings; running recordings keep theirs.
    pub fn save_settings(self: &Arc<Self>, s: Settings) -> Result<()> {
        s.validate()?;
        if let Some(dir) = self.config_path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let text = format!(
            "# KickCapture configuration (shared by the app and the command line).\n\n{}",
            toml::to_string_pretty(&s).context("serializing the configuration")?
        );
        kickcapture_core::util::write_atomic(&self.config_path, text.as_bytes())?;
        *lock(&self.config_mtime) = config_mtime(&self.config_path);
        let new_http = HttpClient::new(&s.network)?;
        *self.http.write().unwrap_or_else(|e| e.into_inner()) = new_http;
        let output_changed = self.settings().general.output_directory != s.general.output_directory;
        *self.settings.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(s);
        if output_changed {
            self.rescan_library();
        }
        youtube::refresh_status_now(self);
        self.feed(FeedKind::Info, "", "Settings saved");
        Ok(())
    }

    /// Picks up what the other app changed on disk: the configuration (if
    /// its file changed) and the YouTube sign-in. Cheap; call every few seconds.
    pub fn sync_from_disk(self: &Arc<Self>) {
        let now = config_mtime(&self.config_path);
        let changed = {
            let mut m = lock(&self.config_mtime);
            let changed = *m != now;
            *m = now;
            changed
        };
        if changed && now.is_some() {
            match Settings::load(Some(self.config_path.as_path())) {
                Ok(s) => {
                    let output_changed = self.settings().general.output_directory != s.general.output_directory;
                    if let Ok(http) = HttpClient::new(&s.network) {
                        *self.http.write().unwrap_or_else(|e| e.into_inner()) = http;
                    }
                    *self.settings.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(s);
                    if output_changed {
                        self.rescan_library();
                    }
                    tracing::info!("settings changed on disk; reloaded");
                }
                Err(e) => tracing::warn!(error = %e, "the configuration file changed but is invalid; keeping the current settings"),
            }
        }
        youtube::refresh_status_now(self);
    }

    pub fn repaint(&self) {
        self.ctx.request_repaint();
    }

    pub fn ctx(&self) -> &egui::Context {
        &self.ctx
    }

    pub fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn feed(&self, kind: FeedKind, channel: &str, text: impl Into<String>) {
        let mut f = lock(&self.feed);
        if f.len() == 500 {
            f.pop_back();
        }
        f.push_front(FeedItem { at: Local::now(), kind, channel: channel.to_owned(), text: text.into() });
        drop(f);
        self.repaint();
    }

    /// The recordings folder (absolute).
    pub fn output_dir(&self) -> PathBuf {
        self.output_dir_for(&self.settings().general.output_directory.to_string_lossy())
    }

    /// Where a configured recordings folder points. A relative path is
    /// inside `Videos/KickCapture` (never next to the executable or the
    /// working directory, which differ between launches).
    pub fn output_dir_for(&self, configured: &str) -> PathBuf {
        let d = PathBuf::from(configured.trim());
        if d.is_absolute() {
            return d;
        }
        let base = dirs::video_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from(".")).join("KickCapture");
        let rel: PathBuf = d.components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect();
        if rel.as_os_str().is_empty() { base } else { base.join(rel) }
    }

    /// Opens a folder or file with the system (Explorer, Finder, ...).
    pub fn open_path(&self, p: &Path) {
        open_with_system(&p.to_string_lossy());
    }

    /// Stops everything (on exit): recordings finish their in-flight
    /// segments and are journaled, so `recover` can finish them later.
    pub fn stop_all(&self) {
        self.shutdown.cancel();
        for s in lock(&self.slots).iter() {
            s.cancel.cancel();
        }
        for w in lock(&self.watchers).iter() {
            w.cancel.cancel();
        }
        for j in lock(&self.jobs).iter() {
            j.cancel.cancel();
        }
    }
}

fn config_mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Opens a URL or path with the system's default handler (best effort).
pub fn open_with_system(target: &str) -> bool {
    use std::process::{Command, Stdio};
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", target]);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(target);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(target);
        c
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
}
