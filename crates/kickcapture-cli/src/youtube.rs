//! `kickcapture youtube ...` (sign-in) and `kickcapture publish` (always
//! started by the user; nothing is ever uploaded automatically).

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use kickcapture_core::config::Settings;
use kickcapture_clips::{CLIP_FILE, CLIP_INFO, ClipInfo, review::Review};
use kickcapture_youtube::{
    Endpoints, Error as YtError, OAuthClient, PublishItem, PublishOptions, PublishedVideo, Publisher, TokenStore,
    metadata::TemplateValues,
    oauth::{Credentials, LoginOptions},
    publish::Progress,
};
use tokio_util::sync::CancellationToken;

use crate::{
    args::{PublishArgs, YoutubeCommand},
    commands::{exit, install_ctrl_c},
    logging,
};

/// The token lives next to the configuration file in use.
fn token_store(config_path: Option<&Path>) -> Result<TokenStore> {
    let config = match config_path {
        Some(p) => p.to_path_buf(),
        None => Settings::default_path().context("no configuration directory on this system")?,
    };
    let dir = config.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    Ok(TokenStore::in_dir(&dir))
}

fn oauth_client(settings: &Settings) -> Result<OAuthClient, YtError> {
    let (id, secret) = settings.youtube.client_credentials().ok_or(YtError::NoClient)?;
    OAuthClient::new(id, secret, Endpoints::default(), settings.network.connect_timeout())
}

fn publisher(settings: &Settings, config_path: Option<&Path>) -> Result<Publisher> {
    Ok(Publisher::new(Credentials::load(oauth_client(settings)?, token_store(config_path)?)?))
}

pub async fn youtube_cmd(settings: Settings, config_path: Option<PathBuf>, cmd: YoutubeCommand) -> Result<ExitCode> {
    let store = token_store(config_path.as_deref())?;
    match cmd {
        YoutubeCommand::Login { no_browser, port } => {
            let client = oauth_client(&settings)?;
            let cancel = CancellationToken::new();
            install_ctrl_c(cancel.clone());
            let opts = LoginOptions { port: port.unwrap_or(0), ..LoginOptions::default() };
            let token = client
                .login(
                    opts,
                    |url| {
                        eprintln!(" Sign in to YouTube in your browser. If it does not open, visit:\n\n {url}\n");
                        if !no_browser && !open_browser(url.as_str()) {
                            eprintln!(" (could not start a browser)");
                        }
                        eprintln!(" Waiting for the sign-in (5 minutes)...");
                    },
                    &cancel,
                )
                .await?;
            store.save(&token)?;
            eprintln!(" Signed in. Uploads are allowed; the token is stored in {}", store.path().display());
            eprintln!(" Note: until your Google Cloud app is verified, YouTube keeps uploaded videos private.");
        }
        YoutubeCommand::Logout => match store.load() {
            Ok(Some(token)) => {
                match oauth_client(&settings) {
                    Ok(client) => match client.revoke(&token).await {
                        Ok(()) => eprintln!(" Access revoked at Google."),
                        Err(e) => eprintln!(" Could not revoke the token at Google ({e}); deleting it locally."),
                    },
                    Err(_) => eprintln!(" No OAuth client configured; deleting the token locally only."),
                }
                store.delete()?;
                eprintln!(" Signed out.");
            }
            Ok(None) => eprintln!(" Not signed in."),
            Err(_) => {
                store.delete()?;
                eprintln!(" Removed a damaged token file.");
            }
        },
        YoutubeCommand::Status => {
            let client = settings.youtube.client_credentials();
            println!("OAuth client:  {}", if client.is_some() { "configured" } else { "NOT configured" });
            println!("Token file:    {}", store.path().display());
            let signed_in = match store.load() {
                Ok(Some(t)) => {
                    let same_client = client.as_ref().is_none_or(|(id, _)| *id == t.client_id);
                    println!("Signed in:     yes, since {}", t.created_at.format("%Y-%m-%d %H:%M UTC"));
                    if !same_client {
                        println!("               (for a different OAuth client: sign in again)");
                    }
                    same_client
                }
                Ok(None) => {
                    println!("Signed in:     no (run `kickcapture youtube login`)");
                    false
                }
                Err(e) => {
                    println!("Signed in:     no ({e})");
                    false
                }
            };
            let y = &settings.youtube;
            println!("Privacy:       {}", y.privacy.as_str());
            println!("Title:         {}", y.title_template);
            println!("Clip title:    {}", y.clip_title_template);
            let ready = client.is_some() && signed_in;
            return Ok(ExitCode::from(if ready { exit::OK } else { exit::ERROR }));
        }
    }
    Ok(ExitCode::from(exit::OK))
}

pub async fn publish_cmd(settings: Settings, config_path: Option<PathBuf>, args: PublishArgs) -> Result<ExitCode> {
    let publish_at = match &args.publish_at {
        Some(t) => {
            let when = chrono::DateTime::parse_from_rfc3339(t)
                .with_context(|| format!("--publish-at `{t}` is not an RFC 3339 time like 2026-11-22T18:00:00Z"))?
                .with_timezone(&chrono::Utc);
            if when <= chrono::Utc::now() + chrono::Duration::minutes(1) {
                bail!("--publish-at must be in the future");
            }
            Some(when)
        }
        None => None,
    };
    if let Some(c) = &args.category
        && (c.is_empty() || !c.bytes().all(|b| b.is_ascii_digit()))
    {
        bail!("--category must be a numeric YouTube category id");
    }
    let privacy = args.privacy.as_deref().map(str::parse).transpose()?;
    if !["auto", "short", "wide", "raw"].contains(&args.file.as_str()) {
        bail!("--file must be auto, short, wide or raw");
    }
    // What to publish: clips, recordings, or (--approved) a recording's kept clips.
    let mut targets: Vec<(PathBuf, bool)> = Vec::new();
    for path in &args.paths {
        let is_clip = path.join(CLIP_INFO).is_file();
        if !is_clip && !path.join(kickcapture_core::storage::MANIFEST_FILE).is_file() {
            bail!(
                "{} is neither a clip (clips/NN with clip.json) nor a recording directory (with manifest.json)",
                path.display()
            );
        }
        if !is_clip && args.approved {
            targets.extend(crate::render::select_clips(std::slice::from_ref(path), true)?.into_iter().map(|c| (c, true)));
        } else {
            targets.push((path.clone(), is_clip));
        }
    }
    // Check every path before signing in or touching the network.
    let mut plan = Vec::with_capacity(targets.len());
    for (path, is_clip) in &targets {
        let (path, is_clip) = (path.as_path(), *is_clip);
        let mut opts = if is_clip {
            PublishOptions::for_clips(&settings.youtube)?
        } else {
            PublishOptions::from_settings(&settings.youtube)?
        };
        if let Some(t) = &args.title {
            opts.title_template.clone_from(t);
        }
        if let Some(d) = &args.description {
            opts.description_template.clone_from(d);
        }
        if let Some(p) = privacy {
            opts.privacy = p;
        }
        if let Some(t) = &args.tags {
            opts.tags.clone_from(t);
        }
        if let Some(c) = &args.category {
            opts.category_id.clone_from(c);
        }
        opts.allow_incomplete |= args.allow_incomplete;
        opts.force = args.force;
        opts.publish_at = publish_at;
        let item = if is_clip {
            let c = clip_item(path, &args.file)?;
            // Your texts from the review page win over the templates.
            if args.title.is_none()
                && let Some(t) = &c.review.title
            {
                opts.title_template.clone_from(t);
            }
            if args.description.is_none()
                && let Some(d) = &c.review.description
            {
                opts.description_template.clone_from(d);
            }
            if c.vertical && settings.youtube.shorts_hashtag && !opts.description_template.to_lowercase().contains("#shorts") {
                opts.description_template.push_str("\n\n#Shorts");
            }
            if args.tags.is_none() {
                opts.tags.extend(c.tags);
            }
            if c.vertical {
                eprintln!(" {}: {} (9:16, uploads as a Short)", path.display(), c.item.files[0]);
            }
            c.item
        } else {
            Publisher::plan_recording(path, &opts)?
        };
        plan.push((item, opts));
    }
    let publisher = publisher(&settings, config_path.as_deref())?;
    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());
    let mut failed = 0;
    for (item, opts) in &plan {
        eprintln!(" Publishing {} ({})", item.dir.display(), opts.privacy.as_str());
        match upload_with_progress(&publisher, item, opts, &cancel).await {
            Ok(videos) => {
                for v in &videos {
                    let note = if v.already_published { " (already published earlier)" } else { "" };
                    let when = opts.publish_at.map(|t| format!(", goes public {}", t.format("%Y-%m-%d %H:%M UTC"))).unwrap_or_default();
                    eprintln!(" Published {} -> {}{note}{when}", v.file, v.url);
                }
            }
            Err(YtError::Cancelled) => {
                eprintln!(" Upload paused. Run the same command again to resume it.");
                return Ok(ExitCode::from(exit::INTERRUPTED_BY_USER));
            }
            // Sign-in and quota problems affect every item: stop.
            Err(e @ (YtError::ReauthRequired(_) | YtError::NotLoggedIn | YtError::NoClient)) => return Err(e.into()),
            Err(e @ YtError::Api { status: 403, .. }) => return Err(e.into()),
            Err(e) => {
                eprintln!(" Failed: {e}");
                failed += 1;
            }
        }
    }
    Ok(ExitCode::from(if failed == 0 { exit::OK } else { exit::ERROR }))
}

/// A clip ready to publish.
struct ClipPlan {
    item: PublishItem,
    /// The file is the 9:16 render (a Short).
    vertical: bool,
    review: Review,
    /// The model's tags.
    tags: Vec<String>,
}

/// A clip directory (`clips/NN`) as something to publish: the file chosen by
/// `which` (`auto`, `short`, `wide`, `raw`), its texts and tags.
fn clip_item(dir: &Path, which: &str) -> Result<ClipPlan> {
    use crate::render::{SHORT_FILE, WIDE_FILE, up_to_date};
    let info = ClipInfo::load(dir)?;
    let review = Review::load(dir)?;
    let fresh = |f: &str| dir.join(f).is_file() && up_to_date(dir, &dir.join(f));
    let file = match which {
        "short" | "wide" => {
            let f = if which == "short" { SHORT_FILE } else { WIDE_FILE };
            if !fresh(f) {
                bail!("{} has no up-to-date {f}; run `kickcapture render {} --format {which}`", dir.display(), dir.display());
            }
            f
        }
        "raw" => CLIP_FILE,
        _ => match [SHORT_FILE, WIDE_FILE].into_iter().find(|f| fresh(f)) {
            Some(f) => f,
            None => {
                if [SHORT_FILE, WIDE_FILE].iter().any(|f| dir.join(f).is_file()) {
                    eprintln!(" {}: the render is older than the clip (it was re-cut); uploading clip.ts", dir.display());
                }
                CLIP_FILE
            }
        },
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
    Ok(ClipPlan { item, vertical: file == SHORT_FILE, review, tags })
}

async fn upload_with_progress(
    publisher: &Publisher,
    item: &PublishItem,
    opts: &PublishOptions,
    cancel: &CancellationToken,
) -> Result<Vec<PublishedVideo>, YtError> {
    let multi = MultiProgress::with_draw_target(ProgressDrawTarget::stderr_with_hz(4));
    let bar = multi.add(ProgressBar::new(0));
    bar.set_style(
        ProgressStyle::with_template(" {prefix} [{bar:30}] {bytes}/{total_bytes} {bytes_per_sec} ETA {eta}")
            .unwrap_or_else(|_| ProgressStyle::default_bar())
            .progress_chars("=> "),
    );
    bar.enable_steady_tick(Duration::from_millis(250));
    logging::set_active(Some(multi.clone()));
    let on_progress = |p: Progress<'_>| {
        if bar.length() != Some(p.total) {
            bar.set_length(p.total);
            let part = if p.count > 1 { format!(" ({}/{})", p.index + 1, p.count) } else { String::new() };
            bar.set_prefix(format!("Uploading {}{part}", p.file));
        }
        bar.set_position(p.sent);
    };
    let result = publisher.publish(item, opts, &on_progress, cancel).await;
    bar.finish_and_clear();
    logging::set_active(None);
    result
}

/// Opens `url` in the default browser (best effort).
pub fn open_browser(url: &str) -> bool {
    use std::process::{Command, Stdio};
    #[cfg(windows)]
    let mut cmd = {
        // `start` would need cmd.exe quoting for `&`; this handler does not.
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use kickcapture_clips::{ai::AiMoment, review::Decision};

    use super::*;

    fn clip(dir: &Path, ai: Option<AiMoment>) {
        let info = ClipInfo {
            version: 1,
            index: 3,
            file: CLIP_FILE.into(),
            channel: "xqc".into(),
            title: Some("chill stream".into()),
            category: Some("Just Chatting".into()),
            recording_id: "rec".into(),
            recording_started_at: Some("2026-11-20T18:00:00Z".parse().unwrap()),
            start: 10.0,
            end: 40.0,
            duration: 30.0,
            peak: 30.0,
            wall_start: None,
            score: 3.5,
            audio_score: 2.0,
            chat_score: 2.0,
            loudness_above_baseline_db: 12.0,
            chat_ratio: 3.0,
            chat_messages: 40,
            chat_top: vec![],
            chat_sample: vec![],
            segments: vec![(0, 5)],
            original: None,
            ai,
        };
        std::fs::write(dir.join(CLIP_INFO), serde_json::to_vec(&info).unwrap()).unwrap();
        std::fs::write(dir.join(CLIP_FILE), b"ts").unwrap();
    }

    fn moment() -> AiMoment {
        AiMoment {
            start: 10.0,
            end: 40.0,
            peak: 30.0,
            category: "funny".into(),
            score: 8,
            title: "He did NOT expect that".into(),
            hook: "Wait for it".into(),
            summary: "The streamer gets surprised.".into(),
            reason: String::new(),
            quote: String::new(),
            sensitive: false,
            tags: vec!["funny".into(), "xqc".into()],
            model: "gpt-6.2-sol".into(),
        }
    }

    #[test]
    fn clips_publish_their_best_file_and_texts() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        clip(d, None);
        // Nothing rendered: clip.ts with the fallback headline.
        let p = clip_item(d, "auto").unwrap();
        assert_eq!(p.item.files, ["clip.ts"]);
        assert!(!p.vertical);
        assert_eq!(p.item.values.render("{headline} | {channel}"), "chill stream (clip 03) | xqc");
        assert!(clip_item(d, "short").is_err(), "--file short needs a render");

        // Rendered after the cut, with the model's notes: the Short, its title and tags.
        clip(d, Some(moment()));
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(d.join("short.mp4"), b"mp4").unwrap();
        let p = clip_item(d, "auto").unwrap();
        assert_eq!(p.item.files, ["short.mp4"]);
        assert!(p.vertical);
        assert_eq!(p.item.values.render("{headline} | {channel}"), "He did NOT expect that | xqc");
        assert_eq!(p.item.values.render("{summary}"), "The streamer gets surprised.");
        assert_eq!(p.tags, ["funny", "xqc"]);
        assert_eq!(clip_item(d, "raw").unwrap().item.files, ["clip.ts"]);

        // Your title from the review page wins.
        Review { decision: Decision::Keep, title: Some("My title".into()), ..Review::default() }.save(d).unwrap();
        assert_eq!(clip_item(d, "auto").unwrap().item.values.headline, "My title");

        // Re-cut after rendering: the stale render is not uploaded.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(d.join(CLIP_FILE), b"re-cut").unwrap();
        assert_eq!(clip_item(d, "auto").unwrap().item.files, ["clip.ts"]);
    }
}
