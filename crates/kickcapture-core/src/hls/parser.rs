//! Single pass, allocation-light M3U8 parser.
//!
//! Written in-house rather than on top of a generic crate because Kick needs
//! first-class handling of `#EXT-X-PREFETCH` (low-latency hints that are
//! *not* completed segments) and because a live recorder re-parses the media
//! playlist every couple of seconds for hours: attribute lists are parsed as
//! borrowed slices and only URLs are allocated.

use url::Url;

use super::playlist::{
    ByteRange, InitSection, KeyInfo, MasterPlaylist, MediaPlaylist, MediaSegment, Playlist,
    PrefetchHint, Rendition, Variant,
};
use crate::{Error, Result};

/// Parses a playlist. `base` is the URL the playlist was fetched from (after
/// redirects); relative URIs are resolved against it.
pub fn parse(text: &str, base: &Url) -> Result<Playlist> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    match lines.next() {
        Some("#EXTM3U") => {}
        _ => return Err(Error::Playlist("missing #EXTM3U header".into())),
    }
    if text.contains("#EXT-X-STREAM-INF") {
        parse_master(lines, base).map(Playlist::Master)
    } else {
        parse_media(lines, base).map(Playlist::Media)
    }
}

/// Convenience: parse and require a media playlist.
pub fn parse_media_playlist(text: &str, base: &Url) -> Result<MediaPlaylist> {
    match parse(text, base)? {
        Playlist::Media(m) => Ok(m),
        Playlist::Master(_) => Err(Error::Playlist("expected a media playlist, got a master playlist".into())),
    }
}

fn resolve(base: &Url, uri: &str) -> Result<Url> {
    let url = base
        .join(uri)
        .map_err(|_| Error::Playlist(format!("invalid URI in playlist ({} chars)", uri.len())))?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        other => Err(Error::Playlist(format!("forbidden URI scheme `{other}` in playlist"))),
    }
}

fn split_tag(line: &str) -> (&str, &str) {
    line.split_once(':').unwrap_or((line, ""))
}

/// Iterator over `KEY=VALUE` pairs of an HLS attribute list. Quoted values
/// are returned without quotes; commas inside quotes are respected.
pub(crate) struct Attrs<'a> {
    rest: &'a str,
}

pub(crate) fn attrs(s: &str) -> Attrs<'_> {
    Attrs { rest: s }
}

impl<'a> Iterator for Attrs<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        let s = self.rest.trim_start_matches([',', ' ']);
        if s.is_empty() {
            return None;
        }
        let eq = s.find('=')?;
        let key = s[..eq].trim();
        let after = &s[eq + 1..];
        let (value, rest) = if let Some(q) = after.strip_prefix('"') {
            match q.find('"') {
                Some(end) => (&q[..end], &q[end + 1..]),
                None => (q, ""),
            }
        } else {
            match after.find(',') {
                Some(end) => (&after[..end], &after[end..]),
                None => (after, ""),
            }
        };
        self.rest = rest;
        Some((key, value.trim()))
    }
}

fn parse_master<'a>(lines: impl Iterator<Item = &'a str>, base: &Url) -> Result<MasterPlaylist> {
    let mut out = MasterPlaylist::default();
    let mut pending: Option<Variant> = None;
    for line in lines {
        if let Some(tag) = line.strip_prefix('#') {
            let (name, value) = split_tag(tag);
            match name {
                "EXT-X-STREAM-INF" => {
                    let mut v = Variant {
                        // placeholder, replaced by the URI line below
                        uri: base.clone(),
                        bandwidth: None,
                        average_bandwidth: None,
                        resolution: None,
                        frame_rate: None,
                        codecs: None,
                        video_group: None,
                        audio_group: None,
                    };
                    for (k, val) in attrs(value) {
                        match k {
                            "BANDWIDTH" => v.bandwidth = val.parse().ok(),
                            "AVERAGE-BANDWIDTH" => v.average_bandwidth = val.parse().ok(),
                            "RESOLUTION" => {
                                v.resolution = val
                                    .split_once(['x', 'X'])
                                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                            }
                            "FRAME-RATE" => v.frame_rate = val.parse().ok().filter(|f: &f64| f.is_finite()),
                            "CODECS" => v.codecs = Some(val.to_owned()),
                            "VIDEO" => v.video_group = Some(val.to_owned()),
                            "AUDIO" => v.audio_group = Some(val.to_owned()),
                            _ => {}
                        }
                    }
                    pending = Some(v);
                }
                "EXT-X-MEDIA" => {
                    let mut media_type = String::new();
                    let mut group_id = String::new();
                    let mut rname = None;
                    let mut uri = None;
                    for (k, val) in attrs(value) {
                        match k {
                            "TYPE" => media_type = val.to_owned(),
                            "GROUP-ID" => group_id = val.to_owned(),
                            "NAME" => rname = Some(val.to_owned()),
                            "URI" => uri = Some(resolve(base, val)?),
                            _ => {}
                        }
                    }
                    out.renditions.push(Rendition { media_type, group_id, name: rname, uri });
                }
                _ => {}
            }
        } else if let Some(mut v) = pending.take() {
            v.uri = resolve(base, line)?;
            out.variants.push(v);
        }
    }
    if out.variants.is_empty() {
        return Err(Error::Playlist("master playlist has no variants".into()));
    }
    Ok(out)
}

/// Largest accepted media / discontinuity sequence number. Real streams
/// are nowhere near it; the headroom keeps all sequence arithmetic
/// (`seq + index`, `seq + 1`) free of overflow given the playlist size cap.
pub const MAX_SEQUENCE: u64 = 1 << 62;

fn parse_byte_range(value: &str, next_offset: u64) -> Option<ByteRange> {
    let (len, off) = match value.split_once('@') {
        Some((l, o)) => (l.parse().ok()?, o.parse().ok()?),
        None => (value.parse().ok()?, next_offset),
    };
    // An empty range or one ending past u64::MAX is never valid, and would
    // overflow the next segment's implicit offset.
    if len == 0 || off.checked_add(len).is_none() {
        return None;
    }
    Some(ByteRange { length: len, offset: off })
}

fn parse_media<'a>(lines: impl Iterator<Item = &'a str>, base: &Url) -> Result<MediaPlaylist> {
    let mut pl = MediaPlaylist { target_duration: 0.0, ..Default::default() };
    // Per-segment pending state.
    let mut duration: Option<f64> = None;
    let mut title: Option<String> = None;
    let mut discontinuity = false;
    let mut byte_range: Option<ByteRange> = None;
    let mut pdt: Option<String> = None;
    let mut gap = false;
    // Sticky state.
    let mut key: Option<KeyInfo> = None;
    let mut init: Option<InitSection> = None;
    let mut next_offset = 0u64;
    let mut disc_count = 0u64;
    let mut prefetch_disc = false;

    for line in lines {
        let Some(tag) = line.strip_prefix('#') else {
            // URI line: completes a segment.
            let dur = duration
                .take()
                .ok_or_else(|| Error::Playlist("segment URI without #EXTINF".into()))?;
            let sequence = pl.media_sequence + pl.segments.len() as u64;
            if discontinuity {
                disc_count += 1;
            }
            pl.segments.push(MediaSegment {
                sequence,
                uri: resolve(base, line)?,
                duration: dur,
                title: title.take(),
                discontinuity,
                discontinuity_sequence: pl.discontinuity_sequence + disc_count,
                byte_range: byte_range.take(),
                init: init.clone(),
                key: key.clone(),
                program_date_time: pdt.take(),
                gap,
            });
            discontinuity = false;
            gap = false;
            continue;
        };
        let (name, value) = split_tag(tag);
        match name {
            "EXTINF" => {
                let (d, t) = value.split_once(',').unwrap_or((value, ""));
                let d: f64 = d
                    .trim()
                    .parse()
                    .ok()
                    .filter(|d: &f64| d.is_finite() && *d >= 0.0)
                    .ok_or_else(|| Error::Playlist("invalid #EXTINF duration".into()))?;
                duration = Some(d);
                let t = t.trim();
                title = (!t.is_empty()).then(|| t.to_owned());
            }
            "EXT-X-TARGETDURATION" => {
                pl.target_duration = value
                    .trim()
                    .parse()
                    .ok()
                    .filter(|d: &f64| d.is_finite() && *d > 0.0)
                    .ok_or_else(|| Error::Playlist("invalid #EXT-X-TARGETDURATION".into()))?;
            }
            "EXT-X-MEDIA-SEQUENCE" => {
                // RFC 8216 4.3.3.2: must precede the first segment; later
                // occurrences would renumber what was already parsed.
                if !pl.segments.is_empty() || !pl.prefetch.is_empty() {
                    return Err(Error::Playlist("#EXT-X-MEDIA-SEQUENCE after the first segment".into()));
                }
                pl.media_sequence = value
                    .trim()
                    .parse()
                    .ok()
                    .filter(|&n| n <= MAX_SEQUENCE)
                    .ok_or_else(|| Error::Playlist("invalid #EXT-X-MEDIA-SEQUENCE".into()))?;
            }
            "EXT-X-DISCONTINUITY-SEQUENCE" => {
                pl.discontinuity_sequence = value.trim().parse().ok().filter(|&n| n <= MAX_SEQUENCE).unwrap_or(0);
            }
            "EXT-X-DISCONTINUITY" => discontinuity = true,
            "EXT-X-GAP" => gap = true,
            "EXT-X-ENDLIST" => pl.end_list = true,
            "EXT-X-PLAYLIST-TYPE" => pl.playlist_type = Some(value.trim().to_owned()),
            "EXT-X-PROGRAM-DATE-TIME" => pdt = Some(value.trim().to_owned()),
            "EXT-X-BYTERANGE" => {
                let r = parse_byte_range(value.trim(), next_offset)
                    .ok_or_else(|| Error::Playlist("invalid #EXT-X-BYTERANGE".into()))?;
                next_offset = r.offset + r.length;
                byte_range = Some(r);
            }
            "EXT-X-KEY" => {
                let mut method = String::from("NONE");
                let mut uri = None;
                for (k, v) in attrs(value) {
                    match k {
                        "METHOD" => method = v.to_owned(),
                        "URI" => uri = Some(v.to_owned()),
                        _ => {}
                    }
                }
                key = (!method.eq_ignore_ascii_case("NONE")).then_some(KeyInfo { method, uri });
            }
            "EXT-X-MAP" => {
                let mut uri = None;
                let mut range = None;
                for (k, v) in attrs(value) {
                    match k {
                        "URI" => uri = Some(resolve(base, v)?),
                        "BYTERANGE" => range = parse_byte_range(v, 0),
                        _ => {}
                    }
                }
                let uri = uri.ok_or_else(|| Error::Playlist("#EXT-X-MAP without URI".into()))?;
                init = Some(InitSection { uri, byte_range: range });
            }
            "EXT-X-PART-INF" => {
                pl.part_target = attrs(value)
                    .find(|(k, _)| *k == "PART-TARGET")
                    .and_then(|(_, v)| v.parse().ok());
            }
            // Kick / IVS low-latency extension.
            "EXT-X-PREFETCH-DISCONTINUITY" => prefetch_disc = true,
            "EXT-X-PREFETCH" => {
                let uri = resolve(base, value.trim())?;
                let predicted_sequence =
                    pl.media_sequence + pl.segments.len() as u64 + pl.prefetch.len() as u64;
                pl.prefetch.push(PrefetchHint { uri, predicted_sequence, discontinuity: prefetch_disc });
                prefetch_disc = false;
            }
            _ => {}
        }
    }
    if pl.target_duration <= 0.0 {
        // Lenient: derive from the longest segment.
        pl.target_duration = pl.segments.iter().map(|s| s.duration).fold(0.0, f64::max).ceil().max(1.0);
    }
    Ok(pl)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://cdn.example.com/live/1080p60/playlist.m3u8?token=abc").unwrap()
    }

    #[test]
    fn attribute_lists() {
        let v: Vec<_> = attrs(r#"BANDWIDTH=1,CODECS="avc1.4d,mp4a.40.2",VIDEO="x""#).collect();
        assert_eq!(v, [("BANDWIDTH", "1"), ("CODECS", "avc1.4d,mp4a.40.2"), ("VIDEO", "x")]);
    }

    #[test]
    fn master_playlist() {
        let text = include_str!("../../tests/fixtures/master.m3u8");
        let Playlist::Master(m) = parse(text, &base()).unwrap() else { panic!() };
        assert_eq!(m.variants.len(), 5);
        let v = &m.variants[0];
        assert_eq!(v.resolution, Some((1920, 1080)));
        assert_eq!(v.frame_rate, Some(60.0));
        assert_eq!(v.video_group.as_deref(), Some("1080p60"));
        assert_eq!(v.uri.as_str(), "https://cdn.example.com/live/1080p60/1080p60/playlist.m3u8");
        assert!(m.renditions.iter().any(|r| r.name.as_deref() == Some("720p60")));
    }

    #[test]
    fn media_playlist() {
        let text = include_str!("../../tests/fixtures/media.m3u8");
        let m = parse_media_playlist(text, &base()).unwrap();
        assert_eq!(m.media_sequence, 1000);
        assert_eq!(m.target_duration, 4.0);
        assert_eq!(m.segments.len(), 4);
        assert_eq!(m.segments[3].sequence, 1003);
        assert!(m.segments[2].discontinuity);
        assert_eq!(m.segments[1].discontinuity_sequence, 0);
        assert_eq!(m.segments[3].discontinuity_sequence, 1);
        assert_eq!(m.segments[0].uri.as_str(), "https://cdn.example.com/live/1080p60/segment1000.ts");
        assert!(m.prefetch.is_empty());
        assert!(!m.end_list);
        assert!(!m.is_encrypted());
    }

    #[test]
    fn kick_prefetch_is_not_a_segment() {
        let text = include_str!("../../tests/fixtures/low_latency.m3u8");
        let m = parse_media_playlist(text, &base()).unwrap();
        assert_eq!(m.segments.len(), 3);
        assert_eq!(m.prefetch.len(), 2);
        assert_eq!(m.prefetch[0].predicted_sequence, 503);
        assert_eq!(m.prefetch[1].predicted_sequence, 504);
        assert!(m.prefetch[0].uri.as_str().ends_with("seg503.ts"));
        assert!(m.segments.iter().all(|s| !s.uri.as_str().ends_with("seg503.ts")));
    }

    #[test]
    fn rejects_out_of_range_or_misplaced_media_sequence() {
        let base = Url::parse("https://h/p.m3u8").unwrap();
        let huge = "#EXTM3U
#EXT-X-TARGETDURATION:2
#EXT-X-MEDIA-SEQUENCE:18446744073709551615
#EXTINF:2,
a.ts
#EXTINF:2,
b.ts
";
        assert!(parse_media_playlist(huge, &base).is_err());
        let late = "#EXTM3U
#EXT-X-TARGETDURATION:2
#EXT-X-MEDIA-SEQUENCE:500
#EXTINF:2,
a.ts
#EXT-X-MEDIA-SEQUENCE:0
#EXTINF:2,
b.ts
";
        assert!(parse_media_playlist(late, &base).is_err());
    }

    #[test]
    fn rejects_overflowing_or_empty_byte_ranges() {
        assert!(parse_byte_range("4294967296@18446744073709551615", 0).is_none());
        assert!(parse_byte_range("0@10", 0).is_none());
        assert!(parse_byte_range("10", u64::MAX - 5).is_none());
        assert_eq!(parse_byte_range("10@5", 0), Some(ByteRange { length: 10, offset: 5 }));
    }

    #[test]
    fn fmp4_byterange_key_endlist() {
        let text = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@0\"\n\
                    #EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:2,\n#EXT-X-BYTERANGE:1000@720\nmain.mp4\n\
                    #EXTINF:2,\n#EXT-X-BYTERANGE:500\nmain.mp4\n#EXT-X-ENDLIST\n";
        let m = parse_media_playlist(text, &base()).unwrap();
        assert!(m.end_list);
        assert!(m.is_encrypted());
        assert_eq!(m.media_type(), super::super::MediaType::Fmp4);
        assert_eq!(m.segments[1].byte_range, Some(ByteRange { length: 500, offset: 1720 }));
        assert_eq!(m.segments[0].init.as_ref().unwrap().byte_range, Some(ByteRange { length: 720, offset: 0 }));
    }

    #[test]
    fn rejects_garbage_and_bad_schemes() {
        assert!(parse("hello", &base()).is_err());
        assert!(parse("#EXTM3U\n#EXTINF:1,\nfile:///etc/passwd\n", &base()).is_err());
        assert!(parse("#EXTM3U\nseg.ts\n", &base()).is_err());
        assert!(parse("#EXTM3U\n#EXTINF:nan,\nseg.ts\n", &base()).is_err());
    }
}
