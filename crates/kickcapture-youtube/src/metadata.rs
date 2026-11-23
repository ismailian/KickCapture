//! Video metadata from templates, normalized to what the YouTube Data API
//! accepts: titles up to 100 characters, descriptions up to 5000 bytes, no
//! `<` / `>` anywhere, and at most 500 characters of tags.

use chrono::{DateTime, Utc};
use kickcapture_core::{config::Privacy, storage::Manifest};
use serde_json::json;

pub const MAX_TITLE_CHARS: usize = 100;
pub const MAX_DESCRIPTION_BYTES: usize = 5000;
pub const MAX_TAGS_CHARS: usize = 500;
const FALLBACK_TITLE: &str = "Kick livestream";

#[derive(Debug, Clone, PartialEq)]
pub struct VideoMetadata {
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub category_id: String,
    pub privacy: Privacy,
    pub made_for_kids: bool,
    pub recorded_at: Option<DateTime<Utc>>,
    /// Scheduled release: the video stays private until then.
    pub publish_at: Option<DateTime<Utc>>,
}

impl VideoMetadata {
    /// The `videos.insert` resource body (parts `snippet,status,recordingDetails`).
    pub fn to_resource(&self) -> serde_json::Value {
        let mut v = json!({
            "snippet": {
                "title": self.title,
                "description": self.description,
                "tags": self.tags,
                "categoryId": self.category_id,
            },
            "status": {
                "privacyStatus": self.privacy.as_str(),
                "selfDeclaredMadeForKids": self.made_for_kids,
            },
        });
        if let Some(t) = self.publish_at {
            // YouTube only schedules private videos.
            v["status"]["privacyStatus"] = json!("private");
            v["status"]["publishAt"] = json!(t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        }
        if let Some(t) = self.recorded_at {
            v["recordingDetails"] = json!({ "recordingDate": t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true) });
        }
        v
    }
}

/// Values available to `{placeholders}`.
#[derive(Debug, Clone, Default)]
pub struct TemplateValues {
    pub channel: String,
    pub title: String,
    pub category: String,
    pub date: String,
    pub time: String,
    /// Clip number (`01`); empty for whole recordings.
    pub clip: String,
    /// The clip's own title: yours from the review page, else the model's,
    /// else `{title} (clip {clip})`.
    pub headline: String,
    /// One sentence on what happens in the clip (the model's), or empty.
    pub summary: String,
}

impl TemplateValues {
    pub fn from_manifest(m: &Manifest) -> Self {
        let started = m.started_at;
        Self {
            channel: m.channel.clone(),
            title: m.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "Livestream".into()),
            category: m.category.clone().unwrap_or_else(|| "Unknown".into()),
            date: started.map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_default(),
            time: started.map(|t| t.format("%H:%M").to_string()).unwrap_or_default(),
            clip: String::new(),
            headline: m.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "Livestream".into()),
            summary: String::new(),
        }
    }

    /// Replaces known placeholders in a single pass, so values that happen
    /// to contain `{...}` are never expanded again.
    pub fn render(&self, template: &str) -> String {
        let mut out = String::with_capacity(template.len() + 64);
        let mut rest = template;
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            let value = after.find('}').and_then(|close| {
                let v = match &after[..close] {
                    "channel" => &self.channel,
                    "title" => &self.title,
                    "category" => &self.category,
                    "date" => &self.date,
                    "time" => &self.time,
                    "clip" => &self.clip,
                    "headline" => &self.headline,
                    "summary" => &self.summary,
                    _ => return None,
                };
                Some((v, close))
            });
            match value {
                Some((v, close)) => {
                    out.push_str(v);
                    rest = &after[close + 1..];
                }
                None => {
                    out.push('{');
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }
}

/// Single-line title: control characters become spaces, whitespace runs
/// collapse, `<`/`>` are dropped, cut to 100 characters.
pub fn clean_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_TITLE_CHARS * 4));
    let mut space = false;
    let mut count = 0;
    for c in raw.chars().filter(|c| !matches!(c, '<' | '>')) {
        let c = if c.is_control() || c.is_whitespace() { ' ' } else { c };
        if c == ' ' {
            if out.is_empty() || space {
                continue;
            }
            space = true;
        } else {
            space = false;
        }
        if count == MAX_TITLE_CHARS {
            break;
        }
        out.push(c);
        count += 1;
    }
    let t = out.trim_end().to_owned();
    if t.is_empty() { FALLBACK_TITLE.into() } else { t }
}

/// Adds a suffix such as ` (part 2/3)`, shortening the title so the result
/// still fits.
pub fn title_with_suffix(title: &str, suffix: &str) -> String {
    let room = MAX_TITLE_CHARS.saturating_sub(suffix.chars().count());
    let base: String = title.chars().take(room).collect();
    format!("{}{suffix}", base.trim_end())
}

/// Multi-line description: keeps newlines and tabs, drops other control
/// characters and `<`/`>`, cut to 5000 bytes on a character boundary.
pub fn clean_description(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_DESCRIPTION_BYTES));
    for c in raw.chars() {
        if matches!(c, '<' | '>' | '\r') || (c.is_control() && !matches!(c, '\n' | '\t')) {
            continue;
        }
        if out.len() + c.len_utf8() > MAX_DESCRIPTION_BYTES {
            break;
        }
        out.push(c);
    }
    out.trim().to_owned()
}

/// Deduplicated tags within YouTube's 500 character budget (a tag with a
/// space counts its surrounding quotes; tags are comma separated).
pub fn clean_tags<'a>(raw: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut used = 0;
    for tag in raw {
        let tag: String = tag
            .chars()
            .filter(|c| !matches!(c, '<' | '>' | ',' | '"') && !c.is_control())
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if tag.is_empty() || out.iter().any(|t| t.eq_ignore_ascii_case(&tag)) {
            continue;
        }
        let cost = tag.chars().count() + if tag.contains(' ') { 2 } else { 0 } + usize::from(!out.is_empty());
        if used + cost > MAX_TAGS_CHARS {
            continue;
        }
        used += cost;
        out.push(tag);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values() -> TemplateValues {
        TemplateValues {
            channel: "xqc".into(),
            title: "{date} <b>chill</b>".into(),
            category: "Just Chatting".into(),
            date: "2026-11-20".into(),
            time: "18:30".into(),
            clip: "03".into(),
            headline: "He did NOT expect that".into(),
            summary: "A surprise.".into(),
        }
    }

    #[test]
    fn renders_placeholders_once() {
        let v = values();
        assert_eq!(v.render("{channel} - {title} ({date})"), "xqc - {date} <b>chill</b> (2026-11-20)");
        assert_eq!(v.render("{unknown} {channel"), "{unknown} {channel");
        assert_eq!(v.render("clip {clip}"), "clip 03");
        assert_eq!(v.render("{headline} | {channel}"), "He did NOT expect that | xqc");
        assert_eq!(v.render("{summary}"), "A surprise.");
        assert_eq!(v.render("{{channel}}"), "{xqc}");
        assert_eq!(v.render(""), "");
    }

    #[test]
    fn titles_follow_youtube_rules() {
        assert_eq!(clean_title("  a\n\tb  <c>  "), "a b c");
        assert_eq!(clean_title("<>\u{0}"), FALLBACK_TITLE);
        let long = "é".repeat(150);
        assert_eq!(clean_title(&long).chars().count(), 100);
        let t = title_with_suffix(&"x".repeat(100), " (part 2/3)");
        assert_eq!(t.chars().count(), 100);
        assert!(t.ends_with(" (part 2/3)"));
    }

    #[test]
    fn descriptions_keep_lines_and_fit() {
        assert_eq!(clean_description("a\r\nb <i>\u{7}"), "a\nb i");
        let d = clean_description(&"ü".repeat(4000));
        assert!(d.len() <= MAX_DESCRIPTION_BYTES);
        assert!(d.is_char_boundary(d.len()));
    }

    #[test]
    fn tags_are_deduped_and_budgeted() {
        let tags = clean_tags(["kick", "Kick", " just  chatting ", "a,b", "<x>", ""]);
        assert_eq!(tags, ["kick", "just chatting", "ab", "x"]);
        let many: Vec<String> = (0..200).map(|i| format!("tag{i:03}")).collect();
        let kept = clean_tags(many.iter().map(String::as_str));
        let cost: usize = kept.iter().map(|t| t.len()).sum::<usize>() + kept.len() - 1;
        assert!(cost <= MAX_TAGS_CHARS && kept.len() > 50);
    }

    #[test]
    fn resource_has_required_parts() {
        let m = VideoMetadata {
            title: "t".into(),
            description: "d".into(),
            tags: vec!["kick".into()],
            category_id: "20".into(),
            privacy: Privacy::Unlisted,
            made_for_kids: false,
            recorded_at: Some("2026-11-20T18:30:00Z".parse().unwrap()),
            publish_at: None,
        };
        let r = m.to_resource();
        assert!(r["status"].get("publishAt").is_none());
        let scheduled = VideoMetadata { publish_at: Some("2026-11-22T17:00:00Z".parse().unwrap()), ..m.clone() };
        let s = scheduled.to_resource();
        assert_eq!(s["status"]["publishAt"], "2026-11-22T17:00:00Z");
        assert_eq!(s["status"]["privacyStatus"], "private", "scheduled videos must be private");
        assert_eq!(r["status"]["privacyStatus"], "unlisted");
        assert_eq!(r["snippet"]["categoryId"], "20");
        assert_eq!(r["recordingDetails"]["recordingDate"], "2026-11-20T18:30:00Z");
    }
}
