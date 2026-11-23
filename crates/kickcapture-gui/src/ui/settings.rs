//! Settings: every option of the configuration file, grouped, with Save
//! (validated) and Revert. Saved to the same config.toml the command line
//! tool reads.

use eframe::egui::{self, RichText, Ui};
use kickcapture_core::config::{ChannelRender, Privacy, Settings};

use crate::{
    app::App,
    engine::{Engine, lock},
    theme::{self, px, Weight},
};

#[derive(Debug, Default)]
pub struct SettingsUi {
    draft: Option<Settings>,
    output_dir: String,
    api_key: String,
    show_key: bool,
    language: String,
    ffmpeg: String,
    client_id: String,
    client_secret: String,
    live_edge: String,
    new_channel: String,
    error: Option<String>,
    saved: bool,
}

impl SettingsUi {
    pub fn load(&mut self, engine: &Engine) {
        let s = (*engine.settings()).clone();
        self.output_dir = s.general.output_directory.display().to_string();
        self.api_key = s.openai.api_key.clone().unwrap_or_default();
        self.language = s.transcription.language.clone().unwrap_or_default();
        self.ffmpeg = s.render.ffmpeg.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        self.client_id = s.youtube.client_id.clone().unwrap_or_default();
        self.client_secret = s.youtube.client_secret.clone().unwrap_or_default();
        self.live_edge = s.recording.live_edge.map(|n| n.to_string()).unwrap_or_default();
        self.draft = Some(s);
        self.error = None;
        self.saved = false;
    }
}

fn group(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    theme::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        theme::section_label(ui, title);
        ui.add_space(px(6.0));
        egui::Grid::new(title).num_columns(2).spacing([px(16.0), px(8.0)]).min_col_width(190.0).show(ui, add);
    });
    ui.add_space(px(10.0));
}

fn label(ui: &mut Ui, text: &str, help: &str) {
    ui.label(RichText::new(text).font(theme::font(12.5, Weight::Medium)).color(theme::TEXT_2)).on_hover_text(help);
}

fn text(ui: &mut Ui, v: &mut String, hint: &str) {
    ui.add(egui::TextEdit::singleline(v).hint_text(hint).font(theme::mono(12.5)).desired_width(px(380.0)));
}

fn options(ui: &mut Ui, id: &str, v: &mut String, choices: &[&str]) {
    egui::ComboBox::from_id_salt(id).selected_text(v.clone()).width(px(200.0)).show_ui(ui, |ui| {
        for c in choices {
            ui.selectable_value(v, (*c).to_owned(), *c);
        }
    });
}

pub fn show(app: &mut App, ui: &mut Ui) {
    if app.settings.draft.is_none() {
        app.settings.load(&app.engine);
    }
    let yt = lock(&app.engine.youtube).clone();
    let mut save = false;
    let mut revert = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Settings").font(theme::font(18.0, Weight::Bold)));
        ui.label(theme::m(app.engine.config_path.display().to_string(), 11.5, theme::MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::primary_button(ui, "Save", true).clicked() {
                save = true;
            }
            if theme::ghost_button(ui, "Revert").clicked() {
                revert = true;
            }
            if app.settings.saved {
                ui.label(RichText::new("saved").color(theme::GREEN));
            }
            if let Some(e) = &app.settings.error {
                ui.label(RichText::new(e).color(theme::RED_TEXT));
            }
        });
    });
    ui.add_space(px(8.0));
    let st = &mut app.settings;
    let Some(s) = st.draft.as_mut() else { return };
    let mut sign_in = false;
    let mut sign_out = false;
    egui::ScrollArea::vertical().id_salt("settings").auto_shrink([false, false]).show(ui, |ui| {
        group(ui, "Storage", |ui| {
            label(ui, "Recordings folder", "Recordings go to <folder>/<channel>/<date_time>/");
            ui.horizontal(|ui| {
                text(ui, &mut st.output_dir, "./recordings");
                if theme::ghost_button(ui, "Open").clicked() {
                    crate::engine::open_with_system(&st.output_dir);
                }
            });
            ui.end_row();
            label(ui, "Keep segment files", "Keep per-segment files after recording.ts is verified");
            ui.checkbox(&mut s.storage.preserve_segments, "");
            ui.end_row();
            label(ui, "Build recording.ts while recording", "Instant stop; segments can be deleted as they go");
            ui.checkbox(&mut s.storage.live_assembly, "");
            ui.end_row();
            label(ui, "Verify checksums on recovery", "");
            ui.checkbox(&mut s.storage.verify_checksums, "");
            ui.end_row();
            label(ui, "Sync segments to disk", "Durability over speed");
            ui.checkbox(&mut s.storage.fsync_segments, "");
            ui.end_row();
            label(ui, "Stop when free space is below", "e.g. 5GB; 0 turns the guard off");
            text(ui, &mut s.storage.min_free_space, "1GB");
            ui.end_row();
        });
        group(ui, "Recording", |ui| {
            label(ui, "Default quality", "best, worst, 1080p60, or a fallback list 1080p60,720p60");
            text(ui, &mut s.recording.default_quality, "best");
            ui.end_row();
            label(ui, "Parallel downloads", "1-32");
            ui.add(egui::DragValue::new(&mut s.recording.segment_concurrency).range(1..=32));
            ui.end_row();
            label(ui, "Retries per segment", "");
            ui.add(egui::DragValue::new(&mut s.recording.max_retries).range(0..=100));
            ui.end_row();
            label(ui, "Record chat", "Used to find moments");
            ui.checkbox(&mut s.recording.capture_chat, "");
            ui.end_row();
            label(ui, "Low latency", "Fetch Kick prefetch segments early");
            ui.checkbox(&mut s.recording.low_latency, "");
            ui.end_row();
            label(ui, "Start behind live by (segments)", "Empty: capture the backlog the playlist offers");
            text(ui, &mut st.live_edge, "");
            ui.end_row();
            label(ui, "Offline grace (s)", "How long a vanished stream is waited for before it counts as ended");
            ui.add(egui::DragValue::new(&mut s.recording.offline_grace_seconds).range(10..=3600));
            ui.end_row();
        });
        group(ui, "AI (OpenAI)", |ui| {
            label(ui, "API key", "Stored in config.toml; the OPENAI_API_KEY environment variable wins if set");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut st.api_key).password(!st.show_key).hint_text("sk-...").font(theme::mono(12.5)).desired_width(px(320.0)));
                ui.checkbox(&mut st.show_key, "show");
            });
            ui.end_row();
            label(ui, "Transcription model", "whisper-1 gives timestamps (subtitles, sentence-aligned cuts); GPT models give text only");
            options(ui, "stt", &mut s.transcription.model, &["whisper-1", "gpt-transcribe", "gpt-4o-transcribe", "gpt-4o-mini-transcribe"]);
            ui.end_row();
            label(ui, "Language", "ISO-639-1 such as en; empty detects");
            text(ui, &mut st.language, "auto");
            ui.end_row();
            label(ui, "Moment finder model", "Reads the transcript with chat and audio markers");
            options(ui, "llm", &mut s.highlights.model, &["gpt-px(6.2)-sol", "gpt-6-luna", "gpt-px(6.1)-terra", "gpt-px(6.2)-astra"]);
            ui.end_row();
            label(ui, "Reasoning effort", "");
            options(ui, "effort", &mut s.highlights.reasoning_effort, &["", "none", "low", "medium", "high", "xhigh"]);
            ui.end_row();
            label(ui, "Minutes per request", "Sections overlap by a minute");
            ui.add(egui::DragValue::new(&mut s.highlights.section_minutes).range(3..=60));
            ui.end_row();
            label(ui, "Clips per hour", "Default number of clips per hour of stream");
            ui.add(egui::DragValue::new(&mut s.highlights.clips_per_hour).range(1.0..=60.0).speed(0.5));
            ui.end_row();
            label(ui, "Requests at once", "");
            ui.add(egui::DragValue::new(&mut s.highlights.concurrency).range(1..=8));
            ui.end_row();
            label(ui, "Move cuts to sentence ends", "");
            ui.checkbox(&mut s.transcription.snap_to_sentences, "");
            ui.end_row();
        });
        group(ui, "Rendering", |ui| {
            label(ui, "FFmpeg", "Empty: the one next to the app, else from the PATH");
            text(ui, &mut st.ffmpeg, "bundled / PATH");
            ui.end_row();
            label(ui, "Format", "");
            options(ui, "fmt", &mut s.render.format, &["short", "wide", "both"]);
            ui.end_row();
            label(ui, "9:16 layout", "blur: whole frame over a blurred copy; crop: a slice; split: facecam over gameplay");
            options(ui, "layout", &mut s.render.layout, &["blur", "crop", "split"]);
            ui.end_row();
            label(ui, "Captions", "");
            ui.checkbox(&mut s.render.captions, "");
            ui.end_row();
            label(ui, "Highlight colour", "#RRGGBB");
            text(ui, &mut s.render.highlight_color, "#FFD400");
            ui.end_row();
            label(ui, "Caption font", "");
            text(ui, &mut s.render.caption_font, "Arial");
            ui.end_row();
            label(ui, "Words on screen", "");
            ui.add(egui::DragValue::new(&mut s.render.words_per_caption).range(1..=8));
            ui.end_row();
            label(ui, "Quality (CRF)", "Lower is better; 18-23 typical");
            ui.add(egui::DragValue::new(&mut s.render.crf).range(0..=51));
            ui.end_row();
            label(ui, "Encoder preset", "");
            options(ui, "preset", &mut s.render.preset, &["ultrafast", "veryfast", "faster", "fast", "medium", "slow"]);
            ui.end_row();
            label(ui, "Hook on screen (s)", "The model's hook at the top; 0 = off");
            ui.add(egui::DragValue::new(&mut s.render.hook_seconds).range(0.0..=10.0).speed(0.1));
            ui.end_row();
        });
        // Per-channel 9:16 framing.
        theme::card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::section_label(ui, "Channel layouts (9:16)");
            ui.label(RichText::new("Regions are x,y,w,h as fractions of the 16:9 frame, e.g. a facecam in the top-right corner: 0.75,0,0.25,0.33").color(theme::MUTED));
            let mut remove = None;
            for (name, c) in s.render.channels.iter_mut() {
                ui.horizontal(|ui| {
                    ui.add_sized([px(110.0), px(20.0)], egui::Label::new(RichText::new(name).font(theme::font(12.5, Weight::SemiBold))));
                    let mut layout = c.layout.clone().unwrap_or_default();
                    options(ui, &format!("cl-{name}"), &mut layout, &["", "blur", "crop", "split"]);
                    c.layout = Some(layout).filter(|l| !l.is_empty());
                    let mut cam = c.facecam.clone().unwrap_or_default();
                    ui.add(egui::TextEdit::singleline(&mut cam).hint_text("facecam x,y,w,h").desired_width(px(150.0)).font(theme::mono(11.5)));
                    c.facecam = Some(cam).filter(|v| !v.trim().is_empty());
                    let mut game = c.gameplay.clone().unwrap_or_default();
                    ui.add(egui::TextEdit::singleline(&mut game).hint_text("gameplay x,y,w,h").desired_width(px(150.0)).font(theme::mono(11.5)));
                    c.gameplay = Some(game).filter(|v| !v.trim().is_empty());
                    if theme::ghost_button(ui, "Remove").clicked() {
                        remove = Some(name.clone());
                    }
                });
            }
            if let Some(r) = remove {
                s.render.channels.remove(&r);
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut st.new_channel).hint_text("channel").desired_width(px(140.0)));
                if theme::ghost_button(ui, "Add channel layout").clicked() && !st.new_channel.trim().is_empty() {
                    s.render.channels.insert(st.new_channel.trim().to_lowercase(), ChannelRender { layout: Some("split".into()), ..ChannelRender::default() });
                    st.new_channel.clear();
                }
            });
        });
        ui.add_space(px(10.0));
        group(ui, "YouTube", |ui| {
            label(ui, "OAuth client id", "A Desktop app client from your Google Cloud project with the YouTube Data API v3");
            text(ui, &mut st.client_id, "....apps.googleusercontent.com");
            ui.end_row();
            label(ui, "OAuth client secret", "");
            ui.add(egui::TextEdit::singleline(&mut st.client_secret).password(true).desired_width(px(380.0)));
            ui.end_row();
            label(ui, "Account", "");
            ui.horizontal(|ui| {
                if yt.signed_in {
                    ui.label(RichText::new(format!("signed in{}", yt.since.as_ref().map(|d| format!(" since {d}")).unwrap_or_default())).color(theme::GREEN));
                    if theme::ghost_button(ui, "Sign out").clicked() {
                        sign_out = true;
                    }
                } else if theme::primary_button(ui, "Sign in with Google", yt.client).on_disabled_hover_text("Save an OAuth client id and secret first").clicked() {
                    sign_in = true;
                }
            });
            ui.end_row();
            label(ui, "Default visibility", "");
            let mut p = s.youtube.privacy.as_str().to_owned();
            options(ui, "privacy", &mut p, &["private", "unlisted", "public"]);
            s.youtube.privacy = p.parse().unwrap_or(Privacy::Private);
            ui.end_row();
            label(ui, "Clip title", "{headline} {channel} {title} {category} {date} {time} {clip} {summary}");
            text(ui, &mut s.youtube.clip_title_template, "{headline} | {channel}");
            ui.end_row();
            label(ui, "Clip description", "");
            ui.add(egui::TextEdit::multiline(&mut s.youtube.clip_description_template).desired_rows(3).desired_width(px(380.0)));
            ui.end_row();
            label(ui, "Add #Shorts to vertical uploads", "");
            ui.checkbox(&mut s.youtube.shorts_hashtag, "");
            ui.end_row();
            label(ui, "Category id", "20 Gaming, 22 People & Blogs, 24 Entertainment");
            text(ui, &mut s.youtube.category_id, "20");
            ui.end_row();
        });
        group(ui, "Network", |ui| {
            label(ui, "Connect timeout (s)", "");
            ui.add(egui::DragValue::new(&mut s.network.connect_timeout_seconds).range(1..=120));
            ui.end_row();
            label(ui, "Request timeout (s)", "");
            ui.add(egui::DragValue::new(&mut s.network.request_timeout_seconds).range(1..=600));
            ui.end_row();
        });
        ui.label(RichText::new("Live previews").font(theme::font(12.5, Weight::Medium)).color(theme::TEXT_2));
        ui.checkbox(&mut app.prefs.previews, "Show live previews in the grid (one small FFmpeg decoder per recording)");
    });
    if sign_in {
        app.engine.youtube_sign_in();
        app.bottom = crate::app::BottomTab::Jobs;
    }
    if sign_out {
        app.engine.youtube_sign_out();
    }
    if revert {
        app.settings.load(&app.engine);
    }
    if save {
        let st = &mut app.settings;
        let mut s = st.draft.clone().expect("draft");
        let opt = |v: &str| Some(v.trim().to_owned()).filter(|v| !v.is_empty());
        s.general.output_directory = opt(&st.output_dir).map(Into::into).unwrap_or_else(|| "./recordings".into());
        s.openai.api_key = opt(&st.api_key);
        s.transcription.language = opt(&st.language);
        s.render.ffmpeg = opt(&st.ffmpeg).map(Into::into);
        s.youtube.client_id = opt(&st.client_id);
        s.youtube.client_secret = opt(&st.client_secret);
        s.recording.live_edge = match opt(&st.live_edge) {
            None => None,
            Some(v) => match v.parse::<u32>() {
                Ok(n) if n > 0 => Some(n),
                _ => {
                    st.error = Some("`Start behind live` must be a positive number of segments".into());
                    return;
                }
            },
        };
        match app.engine.save_settings(s) {
            Ok(()) => {
                app.settings.load(&app.engine);
                app.settings.saved = true;
            }
            Err(e) => {
                app.settings.error = Some(format!("{e:#}"));
                app.settings.saved = false;
            }
        }
    }
}
