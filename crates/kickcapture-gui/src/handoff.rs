//! "Open in Studio" across the two apps, through two small files next to
//! the configuration:
//!
//! - `studio-open.txt`: the recording the studio should show (the capture
//!   app writes it, the studio reads and deletes it);
//! - `studio-alive`: touched by a running studio every second. When it is
//!   fresh the studio picks the request up itself; otherwise the capture
//!   app starts one.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

const REQUEST: &str = "studio-open.txt";
const HEARTBEAT: &str = "studio-alive";
const STUDIO_EXE: &str = if cfg!(windows) { "kickcapture-studio.exe" } else { "kickcapture-studio" };

fn dir(config: &Path) -> PathBuf {
    config.parent().map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn fresh(p: &Path, within: Duration) -> bool {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age < within)
}

/// Capture app: shows `recording` in the studio, starting it if needed.
pub fn open_in_studio(config: &Path, recording: &Path) -> anyhow::Result<()> {
    let d = dir(config);
    std::fs::create_dir_all(&d)?;
    kickcapture_core::util::write_atomic(&d.join(REQUEST), recording.to_string_lossy().as_bytes())?;
    let beat = d.join(HEARTBEAT);
    if !fresh(&beat, Duration::from_secs(4)) {
        let exe = std::env::current_exe()?.with_file_name(STUDIO_EXE);
        std::process::Command::new(&exe).spawn().map_err(|e| anyhow::anyhow!("cannot start {}: {e}", exe.display()))?;
        // Counts as alive while it starts, so a second click doesn't start another.
        std::fs::write(&beat, b"")?;
    }
    Ok(())
}

/// Studio: keeps the heartbeat fresh and takes open requests.
#[derive(Debug, Default)]
pub struct Inbox {
    last: Option<Instant>,
}

impl Inbox {
    /// Call every frame; does its work at most once a second. An empty path
    /// is a request to come to the front without changing the recording.
    pub fn poll(&mut self, config: &Path) -> Option<PathBuf> {
        if self.last.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return None;
        }
        self.last = Some(Instant::now());
        let d = dir(config);
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(d.join(HEARTBEAT), b"");
        let req = d.join(REQUEST);
        let text = std::fs::read_to_string(&req).ok()?;
        let _ = std::fs::remove_file(&req);
        Some(PathBuf::from(text.trim()))
    }

    /// Studio on exit: the next "Open in Studio" starts a new one at once.
    pub fn close(config: &Path) {
        let _ = std::fs::remove_file(dir(config).join(HEARTBEAT));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trip() {
        let tmp = std::env::temp_dir().join(format!("kc-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let config = tmp.join("config.toml");
        // A fresh heartbeat: the request is only written, no studio is started.
        std::fs::write(tmp.join(HEARTBEAT), b"").unwrap();
        open_in_studio(&config, Path::new("C:/rec/chan/2026-11-27")).unwrap();
        let mut inbox = Inbox::default();
        assert_eq!(inbox.poll(&config), Some(PathBuf::from("C:/rec/chan/2026-11-27")));
        assert!(!tmp.join(REQUEST).exists());
        Inbox::close(&config);
        assert!(!fresh(&tmp.join(HEARTBEAT), Duration::from_secs(4)));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
