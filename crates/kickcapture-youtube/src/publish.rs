//! Publishing, always started by the user: a recording directory (every
//! verified output file becomes one video) or a clip directory. Progress
//! lives in `youtube.json` next to the media, so an interrupted upload
//! resumes where it stopped and a finished one is never uploaded twice
//! (unless forced).

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::UNIX_EPOCH,
};

use chrono::{DateTime, Utc};
use kickcapture_core::{
    config::{Privacy, YoutubeSettings},
    recorder::RecordingStatus,
    storage::{MANIFEST_FILE, Manifest},
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::{
    Error, Result,
    metadata::{TemplateValues, VideoMetadata, clean_description, clean_tags, clean_title, title_with_suffix},
    oauth::Credentials,
    secure_fs::write_private,
    upload::{SessionState, UploadConfig, UploadObserver, Uploader},
    video_url,
};

pub const STATE_FILE: &str = "youtube.json";

/// What to publish and how.
#[derive(Debug, Clone)]
pub struct PublishOptions {
    pub privacy: Privacy,
    pub title_template: String,
    pub description_template: String,
    pub tags: Vec<String>,
    pub category_id: String,
    pub made_for_kids: bool,
    /// Release the video at this time (it is private until then).
    pub publish_at: Option<DateTime<Utc>>,
    /// Publish recordings that are interrupted or have missing segments.
    pub allow_incomplete: bool,
    /// Upload again even if this file was already published.
    pub force: bool,
    pub upload: UploadConfig,
}

impl PublishOptions {
    pub fn from_settings(s: &YoutubeSettings) -> Result<Self> {
        Ok(Self {
            privacy: s.privacy,
            title_template: s.title_template.clone(),
            description_template: s.description_template.clone(),
            tags: s.tags.clone(),
            category_id: s.category_id.clone(),
            made_for_kids: s.made_for_kids,
            publish_at: None,
            allow_incomplete: s.upload_incomplete,
            force: false,
            upload: UploadConfig {
                chunk_size: s.chunk_bytes().map_err(|e| Error::Config(e.to_string()))?,
                notify_subscribers: s.notify_subscribers,
                ..UploadConfig::default()
            },
        })
    }

    /// Same, with the clip title / description templates.
    pub fn for_clips(s: &YoutubeSettings) -> Result<Self> {
        Ok(Self {
            title_template: s.clip_title_template.clone(),
            description_template: s.clip_description_template.clone(),
            ..Self::from_settings(s)?
        })
    }
}

/// What to upload: files of one directory plus the values for the
/// title / description templates.
#[derive(Debug, Clone)]
pub struct PublishItem {
    pub dir: PathBuf,
    pub files: Vec<String>,
    pub values: TemplateValues,
    pub recorded_at: Option<DateTime<Utc>>,
}

impl PublishItem {
    /// A single file in `dir` (a clip).
    pub fn single(dir: &Path, file: &str, values: TemplateValues, recorded_at: Option<DateTime<Utc>>) -> Result<Self> {
        if Path::new(file).file_name().and_then(|n| n.to_str()) != Some(file) {
            return Err(Error::Recording(format!("invalid file name `{file}`")));
        }
        if !dir.join(file).is_file() {
            return Err(Error::Recording(format!("{} does not exist", dir.join(file).display())));
        }
        Ok(Self { dir: dir.to_path_buf(), files: vec![file.to_owned()], values, recorded_at })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedVideo {
    pub file: String,
    pub video_id: String,
    pub url: String,
    /// Published by an earlier run; nothing was uploaded now.
    pub already_published: bool,
}

/// Progress of one file of a recording.
#[derive(Debug, Clone, Copy)]
pub struct Progress<'a> {
    pub file: &'a str,
    pub index: usize,
    pub count: usize,
    pub sent: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PublishState {
    #[serde(default)]
    uploads: Vec<FileState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileState {
    file: String,
    size: u64,
    /// Modification time (ns since the Unix epoch) when the upload started:
    /// a changed file never continues an old session.
    modified_ns: Option<u128>,
    #[serde(default)]
    session: Option<SessionState>,
    #[serde(default)]
    video_id: Option<String>,
    #[serde(default)]
    uploaded_at: Option<DateTime<Utc>>,
}

impl FileState {
    fn matches(&self, size: u64, modified_ns: Option<u128>) -> bool {
        self.size == size && self.modified_ns == modified_ns
    }
}

#[derive(Debug)]
pub struct Publisher {
    creds: Credentials,
}

impl Publisher {
    pub fn new(creds: Credentials) -> Self {
        Self { creds }
    }

    pub fn credentials(&self) -> &Credentials {
        &self.creds
    }

    /// Checks that the recording in `dir` can be published, without
    /// contacting YouTube.
    pub fn plan_recording(dir: &Path, opts: &PublishOptions) -> Result<PublishItem> {
        let path = dir.join(MANIFEST_FILE);
        if !path.is_file() {
            return Err(Error::Recording(format!("{} is not a KickCapture recording (no {MANIFEST_FILE})", dir.display())));
        }
        let m = Manifest::load(&path)?;
        if !m.status.is_terminal() {
            return Err(Error::Recording(format!(
                "the recording is not finished (status {}); wait for it or run `kickcapture recover`",
                m.status
            )));
        }
        let complete = m.status == RecordingStatus::Completed && m.missing_segments.is_empty();
        if !complete && !opts.allow_incomplete {
            return Err(Error::Recording(format!(
                "the recording is incomplete ({}, {} missing segments); pass --allow-incomplete or set \
                 youtube.upload_incomplete = true to publish it anyway",
                m.status,
                m.missing_segments.len()
            )));
        }
        let files: Vec<String> = m
            .outputs
            .iter()
            .filter(|o| o.size > 0 && (o.verified || opts.allow_incomplete))
            .map(|o| o.filename.clone())
            .collect();
        if files.is_empty() {
            return Err(Error::Recording(
                "no verified output file; run `kickcapture recover <dir>` to assemble it".into(),
            ));
        }
        for f in &files {
            // Output names come from the manifest: refuse anything that is
            // not a plain file name inside the recording directory.
            if Path::new(f).file_name().and_then(|n| n.to_str()) != Some(f.as_str()) {
                return Err(Error::Recording(format!("invalid output name `{f}` in the manifest")));
            }
        }
        Ok(PublishItem { dir: dir.to_path_buf(), values: TemplateValues::from_manifest(&m), recorded_at: m.started_at, files })
    }

    /// Uploads every file of `item`, one video each.
    pub async fn publish(
        &self,
        item: &PublishItem,
        opts: &PublishOptions,
        on_progress: &(dyn Fn(Progress<'_>) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<Vec<PublishedVideo>> {
        let (dir, files, values) = (&item.dir, &item.files, &item.values);
        let state_path = dir.join(STATE_FILE);
        let state = Mutex::new(load_state(&state_path)?);
        let base_title = clean_title(&values.render(&opts.title_template));
        let description = clean_description(&values.render(&opts.description_template));
        let tags = clean_tags(opts.tags.iter().map(String::as_str));

        let mut published = Vec::with_capacity(files.len());
        let count = files.len();
        for (i, file) in files.iter().enumerate() {
            let path = dir.join(file);
            let meta = std::fs::metadata(&path).map_err(|e| Error::io(format!("reading {}", path.display()), e))?;
            let size = meta.len();
            let modified_ns = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos());

            let resume = {
                let mut st = lock(&state);
                let entry = st.uploads.iter_mut().find(|u| &u.file == file);
                match entry {
                    Some(u) if u.matches(size, modified_ns) && u.video_id.is_some() && !opts.force => {
                        let id = u.video_id.clone().unwrap_or_default();
                        published.push(PublishedVideo {
                            file: file.clone(),
                            url: video_url(&id),
                            video_id: id,
                            already_published: true,
                        });
                        continue;
                    }
                    Some(u) if u.matches(size, modified_ns) && u.video_id.is_none() => u.session.clone(),
                    _ => None,
                }
            };

            let title = if count > 1 {
                title_with_suffix(&base_title, &format!(" (part {}/{count})", i + 1))
            } else {
                base_title.clone()
            };
            let video = VideoMetadata {
                title,
                description: description.clone(),
                tags: tags.clone(),
                category_id: opts.category_id.clone(),
                privacy: opts.privacy,
                made_for_kids: opts.made_for_kids,
                recorded_at: item.recorded_at,
                publish_at: opts.publish_at,
            };
            let observer = Observer {
                state: &state,
                state_path: &state_path,
                file,
                size,
                modified_ns,
                index: i,
                count,
                on_progress,
            };
            let content_type = if file.ends_with(".mp4") { "video/mp4" } else { "video/mp2t" };
            let id = Uploader::new(&self.creds, &opts.upload)
                .upload(&path, content_type, &video, resume, &observer, cancel)
                .await?;
            {
                let mut st = lock(&state);
                let u = upsert(&mut st, file, size, modified_ns);
                u.video_id = Some(id.clone());
                u.uploaded_at = Some(Utc::now());
                u.session = None;
                save_state(&state_path, &st)?;
            }
            tracing::info!(file = %file, video = %video_url(&id), "published to YouTube");
            published.push(PublishedVideo { file: file.clone(), url: video_url(&id), video_id: id, already_published: false });
        }
        Ok(published)
    }
}

struct Observer<'a> {
    state: &'a Mutex<PublishState>,
    state_path: &'a PathBuf,
    file: &'a str,
    size: u64,
    modified_ns: Option<u128>,
    index: usize,
    count: usize,
    on_progress: &'a (dyn Fn(Progress<'_>) + Send + Sync),
}

impl UploadObserver for Observer<'_> {
    fn progress(&self, sent: u64, total: u64) {
        (self.on_progress)(Progress { file: self.file, index: self.index, count: self.count, sent, total });
    }

    fn session_changed(&self, session: Option<&SessionState>) -> Result<()> {
        let mut st = lock(self.state);
        let u = upsert(&mut st, self.file, self.size, self.modified_ns);
        u.session = session.cloned();
        u.video_id = None;
        u.uploaded_at = None;
        save_state(self.state_path, &st)
    }
}

fn lock(m: &Mutex<PublishState>) -> std::sync::MutexGuard<'_, PublishState> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The entry for `file`, reset if the file changed since it was written.
fn upsert<'s>(st: &'s mut PublishState, file: &str, size: u64, modified_ns: Option<u128>) -> &'s mut FileState {
    let idx = match st.uploads.iter().position(|u| u.file == file) {
        Some(i) => i,
        None => {
            st.uploads.push(FileState {
                file: file.to_owned(),
                size,
                modified_ns,
                session: None,
                video_id: None,
                uploaded_at: None,
            });
            st.uploads.len() - 1
        }
    };
    let u = &mut st.uploads[idx];
    if !u.matches(size, modified_ns) {
        *u = FileState { file: file.to_owned(), size, modified_ns, session: None, video_id: None, uploaded_at: None };
    }
    u
}

fn load_state(path: &Path) -> Result<PublishState> {
    match std::fs::read(path) {
        Ok(b) => Ok(serde_json::from_slice(&b).unwrap_or_else(|_| {
            tracing::warn!(file = %path.display(), "damaged upload state ignored; uploads start over");
            PublishState::default()
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PublishState::default()),
        Err(e) => Err(Error::io(format!("reading {}", path.display()), e)),
    }
}

/// Holds live upload session URIs: owner-only, like the token.
fn save_state(path: &Path, st: &PublishState) -> Result<()> {
    let json = serde_json::to_vec_pretty(st).map_err(|e| Error::Config(e.to_string()))?;
    write_private(path, &json)
}

/// Video ids already published from `dir` (empty if none).
pub fn published_videos(dir: &Path) -> Result<Vec<(String, String)>> {
    Ok(load_state(&dir.join(STATE_FILE))?
        .uploads
        .into_iter()
        .filter_map(|u| u.video_id.map(|id| (u.file, id)))
        .collect())
}
