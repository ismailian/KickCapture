//! Small, dependency-free helpers: human readable sizes and durations,
//! atomic file replacement.

use std::{
    io::Write,
    path::Path,
    time::Duration,
};

use crate::{Error, Result};

/// Longest accepted duration (10 years). Anything above is a typo, and
/// unbounded values would overflow `Instant` arithmetic downstream.
pub const MAX_DURATION: Duration = Duration::from_secs(10 * 365 * 86_400);

/// Seconds from untrusted data (playlists, manifests) as a `Duration`:
/// NaN and negatives become zero, overflow saturates. Never panics.
pub fn secs_f64(secs: f64) -> Duration {
    if secs.is_nan() || secs <= 0.0 {
        return Duration::ZERO;
    }
    Duration::try_from_secs_f64(secs).unwrap_or(Duration::MAX)
}

/// Parses `HH:MM:SS`, `MM:SS`, plain seconds, or unit strings such as
/// `90m`, `1h30m`, `45s`, `2h`. At most [`MAX_DURATION`].
pub fn parse_duration(input: &str) -> Result<Duration> {
    let d = parse_duration_unbounded(input)?;
    if d > MAX_DURATION {
        return Err(Error::Config(format!("duration `{input}` is too long (at most 10 years)")));
    }
    Ok(d)
}

fn parse_duration_unbounded(input: &str) -> Result<Duration> {
    let s = input.trim();
    let bad = || Error::Config(format!("invalid duration `{input}` (use HH:MM:SS or e.g. 1h30m)"));
    if s.is_empty() {
        return Err(bad());
    }
    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() > 3 {
            return Err(bad());
        }
        let mut total = 0u64;
        for p in &parts {
            let v: u64 = p.parse().map_err(|_| bad())?;
            total = total.checked_mul(60).and_then(|t| t.checked_add(v)).ok_or_else(bad)?;
        }
        return Ok(Duration::from_secs(total));
    }
    if let Ok(secs) = s.parse::<u64>() {
        return Ok(Duration::from_secs(secs));
    }
    let mut total = 0f64;
    let mut num = String::new();
    let mut saw_unit = false;
    for c in s.chars() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        let mult = match c.to_ascii_lowercase() {
            'h' => 3600.0,
            'm' => 60.0,
            's' => 1.0,
            'd' => 86400.0,
            _ => return Err(bad()),
        };
        let v: f64 = num.parse().map_err(|_| bad())?;
        total += v * mult;
        num.clear();
        saw_unit = true;
    }
    if !num.is_empty() || !saw_unit || !total.is_finite() || total < 0.0 {
        return Err(bad());
    }
    Duration::try_from_secs_f64(total).map_err(|_| bad())
}

/// Parses `20GB`, `1.5GiB`, `500 MB`, `1024` (bytes). Decimal (KB/MB/GB/TB)
/// and binary (KiB/MiB/GiB/TiB) suffixes are both accepted.
pub fn parse_size(input: &str) -> Result<u64> {
    let s = input.trim();
    let bad = || Error::Config(format!("invalid size `{input}` (e.g. 20GB, 512MiB)"));
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let value: f64 = num.parse().map_err(|_| bad())?;
    let mult: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "k" | "kb" => 1e3,
        "m" | "mb" => 1e6,
        "g" | "gb" => 1e9,
        "t" | "tb" => 1e12,
        "kib" => 1024.0,
        "mib" => 1024.0 * 1024.0,
        "gib" => 1024.0 * 1024.0 * 1024.0,
        "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return Err(bad()),
    };
    let bytes = value * mult;
    if !bytes.is_finite() || bytes < 1.0 || bytes > u64::MAX as f64 {
        return Err(bad());
    }
    Ok(bytes as u64)
}

/// `1.42 GB` style formatting (decimal units, matching network conventions).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 { format!("{bytes} B") } else { format!("{v:.2} {}", UNITS[i]) }
}

/// `HH:MM:SS`.
pub fn format_hms(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// Writes `bytes` to `path` atomically: temp file in the same directory,
/// flush + fsync, then rename over the destination.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(|| Error::Manifest("path has no parent".into()))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!(".{name}.tmp"));
    let ctx = |what: &str| format!("{what} {}", tmp.display());
    let mut f = std::fs::File::create(&tmp).map_err(|e| Error::io(ctx("creating"), e))?;
    f.write_all(bytes).map_err(|e| Error::io(ctx("writing"), e))?;
    f.sync_all().map_err(|e| Error::io(ctx("syncing"), e))?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(|e| Error::io(format!("replacing {}", path.display()), e))
}

/// Bytes available to this user on the volume holding `path` (or its
/// nearest existing ancestor). `None` if it cannot be determined.
pub fn available_space(path: &Path) -> Option<u64> {
    let mut p = Some(path);
    while let Some(cur) = p {
        if cur.exists() {
            return fs4::available_space(cur).ok();
        }
        p = cur.parent();
    }
    fs4::available_space(".").ok()
}

/// Fails if fewer than `min_free` bytes are available at `path`
/// (`min_free == 0` disables the check; an unknown amount passes).
pub fn ensure_free_space(path: &Path, min_free: u64) -> Result<()> {
    if min_free == 0 {
        return Ok(());
    }
    match available_space(path) {
        Some(free) if free < min_free => Err(Error::DiskSpace(format!(
            "only {} free at {} (minimum {})",
            format_bytes(free),
            path.display(),
            format_bytes(min_free)
        ))),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("02:00:00").unwrap(), Duration::from_secs(7200));
        assert_eq!(parse_duration("05:30").unwrap(), Duration::from_secs(330));
        assert_eq!(parse_duration("90").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("1h30m").unwrap(), Duration::from_secs(5400));
        assert_eq!(parse_duration("45s").unwrap(), Duration::from_secs(45));
        assert!(parse_duration("abc").is_err());
        assert!(parse_duration("1x").is_err());
        assert!(parse_duration("10m5").is_err());
        assert!(parse_duration("18446744073709551615s").is_err());
        assert!(parse_duration("99999999999h").is_err());
        assert!(parse_duration("3650d").is_ok());
        assert_eq!(secs_f64(f64::NAN), Duration::ZERO);
        assert_eq!(secs_f64(-1.0), Duration::ZERO);
        assert_eq!(secs_f64(1e300), Duration::MAX);
        assert_eq!(secs_f64(1.5), Duration::from_millis(1500));
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("20GB").unwrap(), 20_000_000_000);
        assert_eq!(parse_size("1GiB").unwrap(), 1 << 30);
        assert_eq!(parse_size("500 mb").unwrap(), 500_000_000);
        assert_eq!(parse_size("1024").unwrap(), 1024);
        assert!(parse_size("GB").is_err());
        assert!(parse_size("5XB").is_err());
    }

    #[test]
    fn formatting() {
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1_420_000_000), "1.42 GB");
        assert_eq!(format_hms(Duration::from_secs(754)), "00:12:34");
    }

    #[test]
    fn free_space_guard() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(available_space(&tmp.path().join("not/yet/created")).is_some());
        assert!(ensure_free_space(tmp.path(), 0).is_ok());
        assert!(ensure_free_space(tmp.path(), 1).is_ok());
        assert!(matches!(ensure_free_space(tmp.path(), u64::MAX), Err(Error::DiskSpace(_))));
    }
}
