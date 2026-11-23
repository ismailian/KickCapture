//! Files that ship next to the executable instead of inside it: fonts,
//! icons and FFmpeg. Keeping them out of the binary keeps it small and
//! quick to start.
//!
//! ```text
//! KickCapture/
//!   kickcapture-app.exe
//!   assets/fonts/*.ttf  assets/icons/icon-256.png
//!   ffmpeg/ffmpeg.exe   (optional; otherwise the PATH or the configured one)
//! ```

use std::path::{Path, PathBuf};

/// The folder holding `assets/` (next to the executable; during development
/// the workspace root).
pub fn root() -> PathBuf {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    if let Some(d) = &exe_dir
        && d.join("assets").is_dir()
    {
        return d.clone();
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    if dev.join("assets").is_dir() {
        return dev;
    }
    exe_dir.unwrap_or_else(|| PathBuf::from("."))
}

pub fn fonts_dir() -> PathBuf {
    root().join("assets").join("fonts")
}

pub fn icon_png() -> Option<Vec<u8>> {
    std::fs::read(root().join("assets").join("icons").join("icon-256.png")).ok()
}

/// FFmpeg bundled next to the app, if present.
pub fn bundled_ffmpeg() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    [root().join("ffmpeg").join(name), root().join(name)].into_iter().find(|p| p.is_file())
}
