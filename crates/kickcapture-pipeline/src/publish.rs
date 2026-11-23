//! What to upload for a clip, and with which texts.

use std::path::Path;

use anyhow::{Result, bail};
use kickcapture_clips::{CLIP_FILE, ClipInfo, review::Review};
use kickcapture_core::config::YoutubeSettings;
use kickcapture_youtube::{PublishItem, PublishOptions, metadata::TemplateValues};

use crate::render::{SHORT_FILE, WIDE_FILE, up_to_date};

/// A clip ready to publish.
#[derive(Debug, Clone)]
pub struct ClipPlan {
    pub item: PublishItem,
    /// The file is the 9:16 render (a Short).
    pub vertical: bool,
    pub review: Review,
    /// The model's tags.
    pub tags: Vec<String>,
    /// A render exists but is older than the clip (it was re-cut).
    pub stale_render: bool,
}

/// The file chosen by `which` (`auto`, `short`, `wide`, `raw`), the
/// template values (with `{headline}` and `{summary}`) and tags of a clip.
pub fn clip_plan(dir: &Path, which: &str) -> Result<ClipPlan> {
    let info = ClipInfo::load(dir)?;
    let review = Review::load(dir)?;
    let fresh = |f: &str| dir.join(f).is_file() && up_to_date(dir, &dir.join(f));
    let mut stale_render = false;
    let file = match which {
        "short" | "wide" => {
            let f = if which == "short" { SHORT_FILE } else { WIDE_FILE };
            if !fresh(f) {
                bail!("{} has no up-to-date {f}; render it first", dir.display());
            }
            f
        }
        "raw" => CLIP_FILE,
        "auto" => match [SHORT_FILE, WIDE_FILE].into_iter().find(|f| fresh(f)) {
            Some(f) => f,
            None => {
                stale_render = [SHORT_FILE, WIDE_FILE].iter().any(|f| dir.join(f).is_file());
                CLIP_FILE
            }
        },
        other => bail!("the file must be auto, short, wide or raw (not `{other}`)"),
    };
    let started = info.recording_started_at;
    let stream_title = info.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "Livestream".into());
    let headline = review
        .title
        .clone()
        .or_else(|| info.ai.as_ref().map(|a| a.title.clone()).filter(|t| !t.trim().is_empty()))
        .unwrap_or_else(|| format!("{stream_title} (clip {:02})", info.index));
    let values = TemplateValues {
        channel: info.channel.clone(),
        title: stream_title,
        category: info.category.clone().unwrap_or_else(|| "Unknown".into()),
        date: started.map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_default(),
        time: info.wall_start.or(started).map(|t| t.format("%H:%M").to_string()).unwrap_or_default(),
        clip: format!("{:02}", info.index),
        headline,
        summary: info.ai.as_ref().map(|a| a.summary.clone()).unwrap_or_default(),
    };
    let tags = info.ai.as_ref().map(|a| a.tags.clone()).unwrap_or_default();
    let item = PublishItem::single(dir, file, values, info.wall_start.or(started))?;
    Ok(ClipPlan { item, vertical: file == SHORT_FILE, review, tags, stale_render })
}

/// Applies a clip plan to publishing options: your review texts win over
/// the templates (unless `explicit_texts`), `#Shorts` for vertical uploads,
/// the model's tags (unless `explicit_tags`).
pub fn apply_plan(plan: &ClipPlan, opts: &mut PublishOptions, yt: &YoutubeSettings, explicit_texts: (bool, bool), explicit_tags: bool) {
    if !explicit_texts.0
        && let Some(t) = &plan.review.title
    {
        opts.title_template.clone_from(t);
    }
    if !explicit_texts.1
        && let Some(d) = &plan.review.description
    {
        opts.description_template.clone_from(d);
    }
    if plan.vertical && yt.shorts_hashtag && !opts.description_template.to_lowercase().contains("#shorts") {
        opts.description_template.push_str("\n\n#Shorts");
    }
    if !explicit_tags {
        opts.tags.extend(plan.tags.iter().cloned());
    }
}
