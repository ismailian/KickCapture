//! YouTube: sign-in (browser, installed-app OAuth) and publishing clips.
//! Publishing only ever happens when you click Publish.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context;
use kickcapture_core::config::{Privacy, Settings};
use kickcapture_pipeline::{
    Reporter,
    publish::{apply_plan, clip_plan},
};
use kickcapture_youtube::{
    Endpoints, OAuthClient, PublishOptions, Publisher, TokenStore,
    oauth::{Credentials, LoginOptions},
    publish::Progress,
};

use super::{Engine, jobs::JobKind, lock};

#[derive(Debug, Clone, Default)]
pub struct YoutubeState {
    /// An OAuth client id/secret is configured.
    pub client: bool,
    pub signed_in: bool,
    pub since: Option<String>,
}

fn store(config: &Path) -> TokenStore {
    TokenStore::in_dir(&config.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".")))
}

fn oauth(settings: &Settings) -> anyhow::Result<OAuthClient> {
    let (id, secret) = settings.youtube.client_credentials().ok_or(kickcapture_youtube::Error::NoClient)?;
    Ok(OAuthClient::new(id, secret, Endpoints::default(), settings.network.connect_timeout())?)
}

pub fn refresh_status(engine: &Arc<Engine>) {
    refresh_status_now(engine);
}

pub fn refresh_status_now(engine: &Engine) {
    let s = engine.settings();
    let client = s.youtube.client_credentials();
    let token = store(&engine.config_path).load().ok().flatten();
    let st = YoutubeState {
        client: client.is_some(),
        signed_in: matches!((&client, &token), (Some((id, _)), Some(t)) if *id == t.client_id),
        since: token.map(|t| t.created_at.format("%Y-%m-%d").to_string()),
    };
    *lock(&engine.youtube) = st;
}

/// How to publish a clip.
#[derive(Debug, Clone)]
pub struct PublishRequest {
    pub privacy: Privacy,
    /// `auto`, `short`, `wide` or `raw`.
    pub file: String,
}

impl Engine {
    /// Signs in with Google in the browser.
    pub fn youtube_sign_in(self: &Arc<Self>) {
        self.spawn_job(JobKind::SignIn, "YouTube".into(), Path::new(""), vec!["Sign in"], move |e, r, cancel| async move {
            let client = oauth(&e.settings())?;
            r.info("Sign in in your browser (5 minutes) ...");
            let token = client
                .login(
                    LoginOptions::default(),
                    |url| {
                        if !super::open_with_system(url.as_str()) {
                            tracing::warn!("could not open a browser; open the sign-in link from the log");
                        }
                    },
                    &cancel,
                )
                .await?;
            store(&e.config_path).save(&token)?;
            refresh_status_now(&e);
            Ok("signed in; uploads are allowed".into())
        });
    }

    /// Revokes the token at Google and deletes it.
    pub fn youtube_sign_out(self: &Arc<Self>) {
        let e = Arc::clone(self);
        self.rt.spawn(async move {
            let st = store(&e.config_path);
            if let (Ok(Some(token)), Ok(client)) = (st.load(), oauth(&e.settings())) {
                let _ = client.revoke(&token).await;
            }
            let _ = st.delete();
            refresh_status_now(&e);
            e.repaint();
        });
    }

    /// Uploads one clip (its newest render, a Short when 9:16).
    pub fn publish_job(self: &Arc<Self>, clip: &Path, req: PublishRequest) {
        let c = clip.to_path_buf();
        self.spawn_job(JobKind::Publish, super::jobs::short_name(clip), clip, vec!["Upload"], move |e, r, cancel| async move {
            let settings = e.settings();
            let plan = clip_plan(&c, &req.file)?;
            if plan.stale_render {
                r.warn("The render is older than the clip (it was re-cut); uploading clip.ts. Render again for a Short.");
            }
            let mut opts = PublishOptions::for_clips(&settings.youtube)?;
            opts.privacy = req.privacy;
            apply_plan(&plan, &mut opts, &settings.youtube, (false, false), false);
            let publisher = Publisher::new(Credentials::load(oauth(&settings)?, store(&e.config_path)).context("not signed in to YouTube")?);
            r.info(&format!("Uploading {} ({}) ...", plan.item.files[0], req.privacy.as_str()));
            let reporter = Arc::clone(&r);
            let on_progress = move |p: Progress<'_>| {
                reporter.progress("Uploading", p.sent, p.total.max(1), "bytes");
            };
            let videos = publisher.publish(&plan.item, &opts, &on_progress, &cancel).await?;
            let v = videos.first().context("nothing was uploaded")?;
            Ok(format!("{} -> {}{}", v.file, v.url, if v.already_published { " (published before)" } else { "" }))
        });
    }
}
