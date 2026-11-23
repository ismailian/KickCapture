//! Saved channels (`channels.json` next to the configuration) and their
//! live status, checked in the background at a calm pace.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use self::futures_lite_join::join_limited;
use kickcapture_core::{
    Error,
    kick::normalize_channel,
    resolver::StreamResolver,
    stream::StreamQuality,
};
use serde::{Deserialize, Serialize};

use super::{Engine, FeedKind, lock};

const FILE: &str = "channels.json";
/// Time between two status checks of the whole list.
pub const POLL_EVERY: Duration = Duration::from_secs(60);
/// A status older than this is shown as stale.
pub const STALE_AFTER: Duration = Duration::from_secs(150);

#[derive(Debug, Clone, PartialEq)]
pub enum ChannelStatus {
    Unknown,
    Checking,
    Live { title: Option<String>, category: Option<String>, qualities: Vec<QualityOption> },
    Offline,
    NotFound,
    Error(String),
}

impl ChannelStatus {
    pub fn is_live(&self) -> bool {
        matches!(self, Self::Live { .. })
    }
}

/// A quality the user can pick.
#[derive(Debug, Clone, PartialEq)]
pub struct QualityOption {
    pub name: String,
    pub label: String,
    pub has_video: bool,
}

impl QualityOption {
    fn of(q: &StreamQuality) -> Self {
        Self { name: q.name.clone(), label: q.describe(), has_video: q.has_video() }
    }
}

#[derive(Debug, Clone)]
pub struct ChannelEntry {
    pub name: String,
    /// Watching was on (restarted when the app starts).
    pub watch: bool,
    pub status: ChannelStatus,
    pub checked_at: Option<Instant>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    name: String,
    #[serde(default)]
    watch: bool,
}

fn path(config: &Path) -> PathBuf {
    config.parent().map(|d| d.join(FILE)).unwrap_or_else(|| PathBuf::from(FILE))
}

pub fn load(config: &Path) -> Vec<ChannelEntry> {
    let saved: Vec<Saved> = std::fs::read(path(config)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    saved
        .into_iter()
        .map(|s| ChannelEntry { name: s.name, watch: s.watch, status: ChannelStatus::Unknown, checked_at: None })
        .collect()
}

pub fn save(engine: &Engine) {
    let saved: Vec<Saved> = lock(&engine.channels).iter().map(|c| Saved { name: c.name.clone(), watch: c.watch }).collect();
    let p = path(&engine.config_path);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match serde_json::to_vec_pretty(&saved) {
        Ok(b) => {
            if let Err(e) = kickcapture_core::util::write_atomic(&p, &b) {
                tracing::warn!(error = %e, "could not save the channel list");
            }
        }
        Err(e) => tracing::warn!(error = %e, "could not save the channel list"),
    }
}

impl Engine {
    /// Adds a channel by name or URL; returns its normalized name.
    pub fn add_channel(self: &Arc<Self>, input: &str) -> anyhow::Result<String> {
        let name = normalize_channel(input.trim()).map_err(|e| anyhow::anyhow!("{e}"))?;
        {
            let mut list = lock(&self.channels);
            if list.iter().any(|c| c.name == name) {
                anyhow::bail!("{name} is already in the list");
            }
            list.push(ChannelEntry { name: name.clone(), watch: false, status: ChannelStatus::Unknown, checked_at: None });
        }
        save(self);
        self.check_channel(&name);
        Ok(name)
    }

    pub fn remove_channel(self: &Arc<Self>, name: &str) {
        self.stop_watch(name);
        lock(&self.channels).retain(|c| c.name != name);
        save(self);
    }

    /// Checks one channel now.
    pub fn check_channel(self: &Arc<Self>, name: &str) {
        let e = Arc::clone(self);
        let name = name.to_owned();
        self.rt.spawn(async move { check(&e, &name).await });
    }

    /// Checks every channel now.
    pub fn check_all(self: &Arc<Self>) {
        let e = Arc::clone(self);
        self.rt.spawn(async move { check_all(&e).await });
    }
}

/// Polls the list every [`POLL_EVERY`].
pub fn start_polling(engine: &Arc<Engine>) {
    let e = Arc::clone(engine);
    engine.rt.spawn(async move {
        loop {
            check_all(&e).await;
            tokio::select! {
                () = e.shutdown.cancelled() => return,
                () = tokio::time::sleep(POLL_EVERY) => {}
            }
        }
    });
}

async fn check_all(e: &Arc<Engine>) {
    let names: Vec<String> = lock(&e.channels).iter().map(|c| c.name.clone()).collect();
    // A few at a time: gentle on Kick's API.
    join_limited(
        names.into_iter().map(|n| {
            let e = Arc::clone(e);
            async move { check(&e, &n).await }
        }),
        4,
    )
    .await;
}

async fn check(e: &Arc<Engine>, name: &str) {
    set(e, name, ChannelStatus::Checking, false);
    let resolver = kickcapture_core::kick::KickResolver::new(e.http(), name.to_owned());
    let status = match resolver.resolve(&e.shutdown).await {
        Ok(r) => ChannelStatus::Live {
            title: r.title.clone(),
            category: r.category.clone(),
            qualities: r.available_qualities.iter().map(QualityOption::of).collect(),
        },
        Err(Error::ChannelOffline(_)) => ChannelStatus::Offline,
        Err(Error::ChannelNotFound(_)) => ChannelStatus::NotFound,
        Err(Error::Cancelled) => return,
        Err(err) => ChannelStatus::Error(err.to_string()),
    };
    set(e, name, status, true);
}

fn set(e: &Engine, name: &str, status: ChannelStatus, checked: bool) {
    let mut went_live = None;
    let mut went_offline = false;
    {
        let mut list = lock(&e.channels);
        let Some(c) = list.iter_mut().find(|c| c.name == name) else { return };
        if checked {
            match (&c.status, &status) {
                (ChannelStatus::Live { .. }, ChannelStatus::Live { .. }) | (ChannelStatus::Checking, _) | (_, ChannelStatus::Checking) => {}
                (_, ChannelStatus::Live { title, .. }) => went_live = Some(title.clone()),
                (ChannelStatus::Live { .. }, ChannelStatus::Offline) => went_offline = true,
                _ => {}
            }
            c.checked_at = Some(Instant::now());
        }
        // While checking, keep showing the last known state.
        if !(status == ChannelStatus::Checking && c.checked_at.is_some()) {
            c.status = status.clone();
        }
    }
    // Only real transitions after the first check go to the feed.
    if let Some(title) = went_live {
        e.feed(FeedKind::Live, name, format!("went live{}", title.map(|t| format!(": {t}")).unwrap_or_default()));
    } else if went_offline {
        e.feed(FeedKind::Offline, name, "went offline");
    }
    e.repaint();
}

/// Runs futures with at most `limit` at a time.
mod futures_lite_join {
    use futures::StreamExt;

    pub async fn join_limited<F: std::future::Future<Output = ()>>(futs: impl Iterator<Item = F>, limit: usize) {
        futures::stream::iter(futs).buffer_unordered(limit).collect::<Vec<()>>().await;
    }
}
