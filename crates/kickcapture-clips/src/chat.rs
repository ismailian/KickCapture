//! Chat activity per [`HOP_SECONDS`] on the stream timeline, from
//! `chat.ndjson`. "Hype" messages (laughing, hype emotes, "clip it") count
//! extra.

use std::path::Path;

use kickcapture_core::kick::chat::{CHAT_FILE, ChatLine, read_chat};

use crate::{HOP_SECONDS, Result, timeline::Timeline};

/// Words and emote names that signal a reaction. Matched case-insensitively
/// against whole words and Kick emote names (`[emote:123:KEKW]`).
const HYPE: &[&str] = &[
    "kekw", "lul", "lulw", "lol", "lmao", "lmfao", "omegalul", "icant", "haha", "hahaha", "xd", "pog", "poggers",
    "pogchamp", "w", "ww", "www", "wtf", "omg", "clip", "clipit", "clipped", "insane", "holy", "sheesh", "monkas",
    "pepelaugh", "kappa", "😂", "🤣", "💀", "🔥", "😭",
];

#[derive(Debug, Clone, Default)]
pub struct ChatSignal {
    /// Weighted messages per bin (a hype message counts 1.5).
    pub activity: Vec<f32>,
    /// Plain message count per bin.
    pub messages: Vec<u32>,
    /// `false` where chat was not being captured.
    pub covered: Vec<bool>,
    /// Message texts per bin (for "what chat said" in clip info).
    pub texts: Vec<Vec<String>>,
    pub total_messages: usize,
}

impl ChatSignal {
    pub fn is_empty(&self) -> bool {
        self.total_messages == 0
    }
}

/// Reads the recording's chat (if any) onto the timeline.
pub fn chat_signal(dir: &Path, timeline: &Timeline) -> Result<ChatSignal> {
    let lines = read_chat(&dir.join(CHAT_FILE))?;
    let bins = (timeline.duration / HOP_SECONDS).ceil() as usize;
    let mut sig = ChatSignal {
        activity: vec![0.0; bins],
        messages: vec![0; bins],
        covered: vec![false; bins],
        texts: vec![Vec::new(); bins],
        total_messages: 0,
    };
    if lines.is_empty() {
        return Ok(sig);
    }
    // Coverage: between a `connected: true` and the next `connected: false`.
    let mut connected_since: Option<f64> = None;
    let mark = |from: f64, to: f64, covered: &mut Vec<bool>| {
        let a = (from.max(0.0) / HOP_SECONDS) as usize;
        let b = ((to / HOP_SECONDS).ceil() as usize).min(covered.len());
        for c in covered.iter_mut().take(b).skip(a) {
            *c = true;
        }
    };
    let stream_or_edge = |t: chrono::DateTime<chrono::Utc>| -> f64 {
        timeline.stream_time(t).unwrap_or_else(|| {
            // Before the first or after the last segment: clamp to the edge.
            match timeline.spans.first().and_then(|s| s.wall) {
                Some(first) if t < first => 0.0,
                _ => timeline.duration,
            }
        })
    };
    for line in &lines {
        match line {
            ChatLine::Status { recv, connected: true, .. } => {
                connected_since.get_or_insert(stream_or_edge(*recv));
            }
            ChatLine::Status { recv, connected: false, .. } => {
                if let Some(from) = connected_since.take() {
                    mark(from, stream_or_edge(*recv), &mut sig.covered);
                }
            }
            ChatLine::Msg { at, text, .. } => {
                // `at` has second precision: use the middle of that second.
                let Some(t) = timeline.stream_time(*at + chrono::Duration::milliseconds(500)) else { continue };
                let bin = (t / HOP_SECONDS) as usize;
                if bin >= bins {
                    continue;
                }
                sig.messages[bin] += 1;
                sig.activity[bin] += if is_hype(text) { 1.5 } else { 1.0 };
                if sig.texts[bin].len() < 20 {
                    sig.texts[bin].push(text.clone());
                }
                sig.total_messages += 1;
            }
        }
    }
    if let Some(from) = connected_since {
        mark(from, timeline.duration, &mut sig.covered);
    }
    Ok(sig)
}

/// Words of a message, with Kick emotes reduced to their names.
pub fn tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split_whitespace().flat_map(|w| {
        // `[emote:123:KEKW][emote:456:LUL]` -> KEKW, LUL
        let mut out = Vec::new();
        let mut rest = w;
        while let Some(start) = rest.find("[emote:") {
            let after = &rest[start + 7..];
            let Some(end) = after.find(']') else { break };
            if let Some((_, name)) = after[..end].split_once(':') {
                out.push(name.to_lowercase());
            }
            rest = &after[end + 1..];
        }
        if out.is_empty() {
            let word: String = w.chars().filter(|c| c.is_alphanumeric() || !c.is_ascii()).collect();
            if !word.is_empty() {
                out.push(word.to_lowercase());
            }
        }
        out
    })
}

/// Fragments that mark a hype emote whatever its prefix
/// (`collectiblesGoldenKEKW`, `emojiLol`).
const HYPE_FRAGMENTS: &[&str] = &["kekw", "lul", "lol", "laugh", "lmao", "haha", "icant", "pog", "monka", "sheesh"];

/// Common words that say nothing about a moment.
const STOP_WORDS: &[&str] = &[
    "the", "a", "an", "and", "or", "but", "is", "are", "was", "were", "be", "to", "of", "in", "on", "at", "for",
    "with", "it", "its", "this", "that", "i", "im", "you", "your", "he", "she", "they", "we", "me", "my", "his",
    "her", "so", "do", "does", "did", "not", "no", "yes", "can", "just", "what", "why", "how", "like", "if", "u",
    "ur", "have", "has", "get", "got", "all", "up", "out", "now", "then", "there", "here", "who", "will", "would",
];

pub fn is_hype(text: &str) -> bool {
    tokens(text).any(|t| is_hype_token(&t))
}

pub fn is_hype_token(t: &str) -> bool {
    HYPE.contains(&t) || HYPE_FRAGMENTS.iter().any(|f| t.contains(f))
}

/// Worth showing as "what chat said".
pub fn is_meaningful(t: &str) -> bool {
    t.chars().count() >= 2 && !STOP_WORDS.contains(&t) && !t.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emotes_and_words_tokenize() {
        let t: Vec<String> = tokens("LMAO!! [emote:37226:KEKW][emote:1:LULW] no way").collect();
        assert_eq!(t, ["lmao", "kekw", "lulw", "no", "way"]);
        assert!(is_hype("[emote:37226:KEKW]"));
        assert!(is_hype("hahahahaha"));
        assert!(is_hype("CLIP IT"));
        assert!(!is_hype("hello everyone"));
        assert!(is_hype("[emote:5747996:collectiblesGoldenKEKW]"));
        assert!(is_hype("[emote:1:emojiLol]"));
        assert!(!is_meaningful("the") && !is_meaningful("42") && is_meaningful("kekw"));
    }
}
