//! Your decision about a clip (`review.json` next to `clip.ts`): keep or
//! discard, and the title / description to publish it with. Written by the
//! review page; read by `render --approved` and `publish --approved`.

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, clips::write_json};

pub const REVIEW_FILE: &str = "review.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    #[default]
    Pending,
    Keep,
    Discard,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Keep => "keep",
            Self::Discard => "discard",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Review {
    pub decision: Decision,
    /// Overrides the title template when publishing.
    pub title: Option<String>,
    /// Overrides the description template when publishing.
    pub description: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// Longest title / description accepted (YouTube's limits; publishing
/// cleans them further).
pub const MAX_TITLE: usize = 100;
pub const MAX_DESCRIPTION: usize = 5000;

impl Review {
    /// The review of `clip_dir` (pending if there is none).
    pub fn load(clip_dir: &Path) -> Result<Self> {
        let p = clip_dir.join(REVIEW_FILE);
        match std::fs::read(&p) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| Error::Recording(format!("{} is damaged: {e}", p.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(Error::io(format!("reading {}", p.display()), e)),
        }
    }

    /// Saves it, with empty texts as "none" and over-long ones cut.
    pub fn save(&mut self, clip_dir: &Path) -> Result<()> {
        let norm = |s: &Option<String>, max: usize| {
            s.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(|t| t.chars().take(max).collect::<String>())
        };
        self.title = norm(&self.title, MAX_TITLE).map(|t| t.replace(['\n', '\r'], " "));
        self.description = norm(&self.description, MAX_DESCRIPTION);
        self.updated_at = Some(Utc::now());
        write_json(&clip_dir.join(REVIEW_FILE), self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_is_pending_and_texts_are_normalized() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(Review::load(tmp.path()).unwrap().decision, Decision::Pending);
        let mut r = Review { decision: Decision::Keep, title: Some("  two\nlines ".into()), description: Some("   ".into()), updated_at: None };
        r.save(tmp.path()).unwrap();
        let back = Review::load(tmp.path()).unwrap();
        assert_eq!(back.decision, Decision::Keep);
        assert_eq!(back.title.as_deref(), Some("two lines"));
        assert_eq!(back.description, None);
        assert!(back.updated_at.is_some());
        std::fs::write(tmp.path().join(REVIEW_FILE), b"{\"decision\":\"maybe\"}").unwrap();
        assert!(Review::load(tmp.path()).is_err());
    }
}
