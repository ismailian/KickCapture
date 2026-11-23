//! Burned-in captions as an ASS subtitle file: a few words at a time, the
//! word being spoken highlighted (the "Shorts" look), from word timestamps.

use std::fmt::Write as _;

/// A timed word (seconds from the start of the clip).
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// A timed phrase (used when there are no word timestamps).
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// `#RRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8);

impl Color {
    pub fn parse(s: &str) -> Option<Self> {
        let h = s.trim().strip_prefix('#')?;
        if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
        Some(Self(v(0)?, v(2)?, v(4)?))
    }

    /// ASS colour: `&HAABBGGRR` (alpha 00 = opaque).
    fn ass(self, alpha: u8) -> String {
        format!("&H{alpha:02X}{:02X}{:02X}{:02X}", self.2, self.1, self.0)
    }

    /// Inline override colour: `&HBBGGRR&`.
    fn inline(self) -> String {
        format!("&H{:02X}{:02X}{:02X}&", self.2, self.1, self.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaptionStyle {
    pub font: String,
    /// Font size in script pixels (of `play_res`).
    pub size: u32,
    pub text: Color,
    pub highlight: Color,
    pub outline: Color,
    pub outline_px: f32,
    pub uppercase: bool,
    /// Most words shown at once.
    pub max_words: usize,
    /// Most characters on screen at once.
    pub max_chars: usize,
    /// Distance of the text's bottom from the bottom of the frame.
    pub margin_v: u32,
    /// The script resolution (the output frame size).
    pub play_res: (u32, u32),
}

impl Default for CaptionStyle {
    fn default() -> Self {
        Self {
            font: "Arial".into(),
            size: 88,
            text: Color(0xFF, 0xFF, 0xFF),
            highlight: Color(0xFF, 0xD4, 0x00),
            outline: Color(0, 0, 0),
            outline_px: 7.0,
            uppercase: true,
            max_words: 3,
            max_chars: 18,
            margin_v: 560,
            play_res: (1080, 1920),
        }
    }
}

/// The ASS file for `words` (or, without words, `lines`), ending at `duration`.
/// `hook`: text shown at the top for its first seconds (`(text, seconds)`).
pub fn build_ass(words: &[Word], lines: &[Line], duration: f64, style: &CaptionStyle, hook: Option<(&str, f64)>) -> String {
    let mut out = String::new();
    let (w, h) = style.play_res;
    let _ = write!(
        out,
        "[Script Info]\nScriptType: v4.00+\nPlayResX: {w}\nPlayResY: {h}\nWrapStyle: 0\nScaledBorderAndShadow: yes\nYCbCr Matrix: TV.709\n\n\
         [V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, \
         Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Caption,{font},{size},{primary},{primary},{outline},{back},-1,0,0,0,100,100,1,0,1,{opx:.1},{shadow:.1},2,60,60,{mv},1\n\
         Style: Hook,{font},{hsize},{outline},{outline},{primary},{back},-1,0,0,0,100,100,0,0,3,{hpad:.1},0,8,80,80,{hmv},1\n\n\
         [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        font = style.font.replace(',', " "),
        size = style.size,
        primary = style.text.ass(0),
        outline = style.outline.ass(0),
        back = style.outline.ass(0x80),
        opx = style.outline_px,
        shadow = (style.outline_px / 3.0).max(1.0),
        mv = style.margin_v,
        // The hook: dark text on a light box, at the top.
        hsize = (style.size * 7 / 10).max(10),
        hpad = (style.size as f32 / 6.0).max(4.0),
        hmv = (style.play_res.1 / 9).max(20),
    );
    if let Some((text, secs)) = hook {
        let t = wrap(&clean(text, false), style.max_chars * 2);
        if !t.is_empty() && secs > 0.0 {
            let _ = writeln!(out, "Dialogue: 1,{},{},Hook,,0,0,0,,{{\\fad(150,250)}}{t}", ass_time(0.0), ass_time(secs.min(duration)));
        }
    }
    let words: Vec<Word> = words
        .iter()
        .filter(|w| w.end > w.start && w.start < duration && !clean(&w.text, style.uppercase).is_empty())
        .cloned()
        .collect();
    if !words.is_empty() {
        let groups = group_words(&words, lines, style);
        for (gi, g) in groups.iter().enumerate() {
            let next_start = groups.get(gi + 1).map_or(duration, |n| n[0].start);
            for (j, word) in g.iter().enumerate() {
                let start = word.start;
                let end = match g.get(j + 1) {
                    Some(n) => n.start,
                    None => (word.end + 0.4).min(next_start).min(duration),
                };
                if end - start < 0.02 {
                    continue;
                }
                let mut text = String::new();
                for (k, x) in g.iter().enumerate() {
                    if k > 0 {
                        text.push(' ');
                    }
                    let t = clean(&x.text, style.uppercase);
                    if k == j {
                        let _ = write!(text, "{{\\c{}\\fscx110\\fscy110}}{t}{{\\r}}", style.highlight.inline());
                    } else {
                        text.push_str(&t);
                    }
                }
                let _ = writeln!(out, "Dialogue: 0,{},{},Caption,,0,0,0,,{text}", ass_time(start), ass_time(end));
            }
        }
    } else {
        for l in lines.iter().filter(|l| l.end > l.start && l.start < duration) {
            let text = wrap(&clean(&l.text, style.uppercase), style.max_chars * 2);
            if text.is_empty() {
                continue;
            }
            let _ = writeln!(
                out,
                "Dialogue: 0,{},{},Caption,,0,0,0,,{text}",
                ass_time(l.start.max(0.0)),
                ass_time(l.end.min(duration))
            );
        }
    }
    out
}

/// Words grouped into on-screen captions: at most `max_words` and
/// `max_chars`, a new caption after a pause or at a new phrase.
fn group_words(words: &[Word], lines: &[Line], style: &CaptionStyle) -> Vec<Vec<Word>> {
    let line_of = |w: &Word| lines.iter().position(|l| w.start >= l.start - 0.05 && w.start < l.end);
    let mut groups: Vec<Vec<Word>> = Vec::new();
    for w in words {
        let start_new = match groups.last() {
            None => true,
            Some(g) => {
                let last = &g[g.len() - 1];
                let chars: usize = g.iter().map(|x| x.text.chars().count() + 1).sum::<usize>() + w.text.chars().count();
                g.len() >= style.max_words.max(1)
                    || chars > style.max_chars.max(4)
                    || w.start - last.end > 0.7
                    || line_of(w) != line_of(last)
                    || ends_sentence(&last.text)
            }
        };
        if start_new {
            groups.push(vec![w.clone()]);
        } else if let Some(g) = groups.last_mut() {
            g.push(w.clone());
        }
    }
    groups
}

fn ends_sentence(word: &str) -> bool {
    word.trim_end().ends_with(['.', '!', '?'])
}

/// Text safe for an ASS event: no override braces or backslash escapes.
fn clean(text: &str, uppercase: bool) -> String {
    let t: String = text
        .chars()
        .map(|c| match c {
            '{' => '(',
            '}' => ')',
            '\\' => '/',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if uppercase { t.to_uppercase() } else { t }
}

fn wrap(text: &str, width: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(l) if l.chars().count() + 1 + word.chars().count() <= width => {
                l.push(' ');
                l.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines.join("\\N")
}

/// `H:MM:SS.cc`.
fn ass_time(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as u64;
    format!("{}:{:02}:{:02}.{:02}", cs / 360_000, (cs / 6000) % 60, (cs / 100) % 60, cs % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(start: f64, end: f64, text: &str) -> Word {
        Word { start, end, text: text.into() }
    }

    #[test]
    fn colours_parse_and_convert() {
        let c = Color::parse("#FFD400").unwrap();
        assert_eq!(c, Color(0xFF, 0xD4, 0x00));
        assert_eq!(c.ass(0), "&H0000D4FF");
        assert_eq!(c.inline(), "&H00D4FF&");
        assert!(Color::parse("FFD400").is_none() && Color::parse("#FFD40").is_none() && Color::parse("#GGGGGG").is_none());
    }

    #[test]
    fn words_are_grouped_and_highlighted_one_at_a_time() {
        let words = [
            w(0.0, 0.3, "no"),
            w(0.3, 0.6, "way"),
            w(0.6, 1.0, "he"),
            w(1.0, 1.4, "did"),
            w(1.4, 1.8, "that!"),
            // A pause, then a new caption.
            w(3.0, 3.4, "{\\b1}chat"),
        ];
        let ass = build_ass(&words, &[], 10.0, &CaptionStyle::default(), Some(("He did {not} see that", 3.0)));
        assert!(ass.contains("Dialogue: 1,0:00:00.00,0:00:03.00,Hook,,0,0,0,,{\\fad(150,250)}He did (not) see that"), "{ass}");
        assert!(ass.contains("PlayResX: 1080\nPlayResY: 1920"));
        assert!(ass.contains("Style: Caption,Arial,88,&H00FFFFFF,"));
        let events: Vec<&str> = ass.lines().filter(|l| l.starts_with("Dialogue: 0,")).collect();
        assert_eq!(events.len(), 6, "{ass}");
        assert_eq!(events[0], "Dialogue: 0,0:00:00.00,0:00:00.30,Caption,,0,0,0,,{\\c&H00D4FF&\\fscx110\\fscy110}NO{\\r} WAY HE");
        assert!(events[1].ends_with("NO {\\c&H00D4FF&\\fscx110\\fscy110}WAY{\\r} HE"));
        // "did that!" is the second caption; it stays up 0.4 s after the last word.
        assert!(events[4].starts_with("Dialogue: 0,0:00:01.40,0:00:02.20,") && events[4].contains("DID {"), "{}", events[4]);
        // Braces and backslashes from the transcript cannot inject overrides.
        assert!(events[5].contains("(/B1)CHAT"), "{}", events[5]);
    }

    #[test]
    fn phrases_without_words_become_plain_lines() {
        let lines = [Line { start: 1.0, end: 3.0, text: "this is a longer sentence that needs to wrap somewhere".into() }];
        let ass = build_ass(&[], &lines, 2.5, &CaptionStyle { uppercase: false, ..CaptionStyle::default() }, None);
        let ev = ass.lines().find(|l| l.starts_with("Dialogue:")).unwrap();
        assert!(ev.starts_with("Dialogue: 0,0:00:01.00,0:00:02.50,Caption"), "{ev}");
        assert!(ev.contains("\\N") && ev.contains("this is a"));
        assert_eq!(ass_time(3725.456), "1:02:05.46");
    }
}
