//! Kick channel identifier normalization.

use url::Url;

use crate::{Error, Result};

const MAX_LEN: usize = 64;

/// Accepts `xqc`, `XQC`, `kick.com/xqc`, `https://www.kick.com/xqc?ref=1`,
/// `https://kick.com/xqc/` and returns the validated slug (`xqc`).
///
/// The result is used both in API paths and as a directory name, so only
/// `[a-z0-9_-]` is accepted (no path traversal, no URL injection).
pub fn normalize_channel(input: &str) -> Result<String> {
    let raw = input.trim();
    let invalid = || Error::InvalidChannel(raw.chars().take(80).collect());
    let slug = if raw.contains('/') || raw.contains('.') {
        let with_scheme =
            if raw.contains("://") { raw.to_owned() } else { format!("https://{raw}") };
        let url = Url::parse(&with_scheme).map_err(|_| invalid())?;
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        if host != "kick.com" && host != "www.kick.com" {
            return Err(invalid());
        }
        let mut segments = url.path_segments().ok_or_else(invalid)?.filter(|s| !s.is_empty());
        let first = segments.next().ok_or_else(invalid)?;
        // `kick.com/<channel>` only; videos/clips/categories are not live channels.
        if segments.next().is_some() || matches!(first, "video" | "videos" | "clips" | "categories" | "category") {
            return Err(invalid());
        }
        first.to_owned()
    } else {
        raw.to_owned()
    };
    let slug = slug.to_ascii_lowercase();
    let valid = !slug.is_empty()
        && slug.len() <= MAX_LEN
        && slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !slug.starts_with('-');
    if valid { Ok(slug) } else { Err(invalid()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_common_forms() {
        for input in [
            "xqc",
            "XQC",
            " xqc ",
            "kick.com/xqc",
            "https://kick.com/xqc",
            "https://www.kick.com/xqc/",
            "https://kick.com/xqc?ref=home#chat",
        ] {
            assert_eq!(normalize_channel(input).unwrap(), "xqc", "{input}");
        }
        assert_eq!(normalize_channel("some_user-1").unwrap(), "some_user-1");
    }

    #[test]
    fn rejects_bad_input() {
        for input in [
            "",
            "../etc",
            "a b",
            "https://evil.com/xqc",
            "https://kick.com/",
            "https://kick.com/xqc/videos/1",
            "https://kick.com/video/abc",
            "-rf",
            &"a".repeat(65),
        ] {
            assert!(normalize_channel(input).is_err(), "{input}");
        }
    }
}
