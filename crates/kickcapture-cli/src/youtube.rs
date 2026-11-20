//! `kickcapture youtube ...`, `kickcapture upload` and automatic uploads
//! after `record --upload` / `watch --upload`.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use kickcapture_core::config::Settings;
use kickcapture_youtube::{
    Endpoints, Error as YtError, OAuthClient, PublishOptions, PublishedVideo, Publisher, TokenStore,
    oauth::{Credentials, LoginOptions},
    publish::Progress,
};
use tokio_util::sync::CancellationToken;

use crate::{
    args::{UploadArgs, YoutubeCommand},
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

/// Signed-in publisher; `check` also proves the sign-in still works.
async fn publisher(settings: &Settings, config_path: Option<&Path>, check: bool) -> Result<Publisher> {
    let creds = Credentials::load(oauth_client(settings)?, token_store(config_path)?)?;
    if check {
        creds.access_token(false).await?;
    }
    Ok(Publisher::new(creds))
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
            println!("Auto upload:   {}", if y.auto_upload { "on" } else { "off" });
            println!("Privacy:       {}", y.privacy.as_str());
            println!("Title:         {}", y.title_template);
            let ready = client.is_some() && signed_in;
            return Ok(ExitCode::from(if ready { exit::OK } else { exit::ERROR }));
        }
    }
    Ok(ExitCode::from(exit::OK))
}

pub async fn upload_cmd(settings: Settings, config_path: Option<PathBuf>, args: UploadArgs) -> Result<ExitCode> {
    let mut opts = PublishOptions::from_settings(&settings.youtube)?;
    if let Some(t) = args.title {
        opts.title_template = t;
    }
    if let Some(d) = args.description {
        opts.description_template = d;
    }
    if let Some(p) = &args.privacy {
        opts.privacy = p.parse()?;
    }
    if let Some(t) = args.tags {
        opts.tags = t;
    }
    if let Some(c) = args.category {
        if c.is_empty() || !c.bytes().all(|b| b.is_ascii_digit()) {
            bail!("--category must be a numeric YouTube category id");
        }
        opts.category_id = c;
    }
    if let Some(t) = &args.publish_at {
        let when = chrono::DateTime::parse_from_rfc3339(t)
            .with_context(|| format!("--publish-at `{t}` is not an RFC 3339 time like 2026-11-22T18:00:00Z"))?
            .with_timezone(&chrono::Utc);
        if when <= chrono::Utc::now() + chrono::Duration::minutes(1) {
            bail!("--publish-at must be in the future");
        }
        opts.publish_at = Some(when);
    }
    opts.allow_incomplete |= args.allow_incomplete;
    opts.force = args.force;
    // Fail on an unusable recording before signing in or touching the network.
    Publisher::plan(&args.dir, &opts)?;
    let publisher = publisher(&settings, config_path.as_deref(), false).await?;
    let cancel = CancellationToken::new();
    install_ctrl_c(cancel.clone());
    match upload_with_progress(&publisher, &args.dir, &opts, &cancel).await {
        Ok(videos) => {
            print_published(&videos);
            Ok(ExitCode::from(exit::OK))
        }
        Err(YtError::Cancelled) => {
            eprintln!(" Upload paused. Run the same command again to resume it.");
            Ok(ExitCode::from(exit::INTERRUPTED_BY_USER))
        }
        Err(e) => Err(e.into()),
    }
}

fn print_published(videos: &[PublishedVideo]) {
    for v in videos {
        let note = if v.already_published { " (already published earlier)" } else { "" };
        eprintln!(" Published {} -> {}{note}", v.file, v.url);
    }
}

async fn upload_with_progress(
    publisher: &Publisher,
    dir: &Path,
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
    let result = publisher.publish(dir, opts, &on_progress, cancel).await;
    bar.finish_and_clear();
    logging::set_active(None);
    result
}

/// Uploads after `record` / `watch`, when enabled.
#[derive(Clone)]
pub struct AutoUpload {
    publisher: Arc<Publisher>,
    opts: PublishOptions,
}

impl AutoUpload {
    /// `None` when uploads are off. Fails early (before recording starts)
    /// when they are on but YouTube is not set up.
    pub async fn prepare(settings: &Settings, config_path: Option<&Path>, flag: bool) -> Result<Option<Self>> {
        if !flag && !settings.youtube.auto_upload {
            return Ok(None);
        }
        let opts = PublishOptions::from_settings(&settings.youtube)?;
        let publisher =
            publisher(settings, config_path, true).await.context("uploads are enabled but YouTube is not ready")?;
        Ok(Some(Self { publisher: Arc::new(publisher), opts }))
    }

    /// Uploads one recording with a progress bar (`record`).
    pub async fn run_interactive(&self, dir: &Path, cancel: &CancellationToken) -> bool {
        if let Err(e) = Publisher::plan(dir, &self.opts) {
            eprintln!(" Not uploading: {e}");
            return false;
        }
        eprintln!("\n Uploading to YouTube ({}). Ctrl+C pauses; `kickcapture upload <dir>` resumes.", self.opts.privacy.as_str());
        match upload_with_progress(&self.publisher, dir, &self.opts, cancel).await {
            Ok(videos) => {
                print_published(&videos);
                true
            }
            Err(YtError::Cancelled) => {
                eprintln!(" Upload paused. Resume with: kickcapture upload {}", dir.display());
                false
            }
            Err(e) => {
                eprintln!(" Upload failed: {e}\n Retry with: kickcapture upload {}", dir.display());
                false
            }
        }
    }

    /// Uploads one recording without a progress bar (`watch`).
    pub async fn run_quiet(&self, dir: &Path, cancel: &CancellationToken) -> Result<Vec<PublishedVideo>, YtError> {
        Publisher::plan(dir, &self.opts)?;
        tracing::info!(dir = %dir.display(), "uploading to YouTube");
        let noop = |_: Progress<'_>| {};
        self.publisher.publish(dir, &self.opts, &noop, cancel).await
    }
}

impl std::fmt::Debug for AutoUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoUpload").field("privacy", &self.opts.privacy).finish_non_exhaustive()
    }
}

/// Opens `url` in the default browser (best effort).
fn open_browser(url: &str) -> bool {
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
