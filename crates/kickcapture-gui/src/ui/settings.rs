//! The Settings dialog: every option of the configuration file, in
//! sections, with Save (validated) and Cancel. Saved to the same
//! config.toml the command line tool reads.

use eframe::egui::{self, Align, Layout, Margin, RichText, Sense, Stroke, Ui, vec2};
use kickcapture_core::config::{ChannelRender, Privacy, Settings};

use crate::{
    app::App,
    engine::{Engine, lock},
    theme::{self, Icon, Weight, px},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Storage,
    Recording,
    Ai,
    Render,
    Layouts,
    Youtube,
    Network,
}

const SECTIONS: &[(Section, Icon, &str)] = &[
    (Section::Storage, Icon::Folder, "Storage"),
    (Section::Recording, Icon::Record, "Recording"),
    (Section::Ai, Icon::Bolt, "AI (OpenAI)"),
    (Section::Render, Icon::Film, "Rendering"),
    (Section::Layouts, Icon::Grid, "Channel layouts"),
    (Section::Youtube, Icon::Upload, "YouTube"),
    (Section::Network, Icon::Refresh, "Network"),
];

#[derive(Debug)]
pub struct SettingsUi {
    pub open: bool,
    section: Section,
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
}

impl Default for SettingsUi {
    fn default() -> Self {
        Self {
            open: false,
            section: Section::Storage,
            draft: None,
            output_dir: String::new(),
            api_key: String::new(),
            show_key: false,
            language: String::new(),
            ffmpeg: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            live_edge: String::new(),
            new_channel: String::new(),
            error: None,
        }
    }
}

impl SettingsUi {
    pub fn open(&mut self, engine: &Engine) {
        self.load(engine);
        self.open = true;
    }

    fn load(&mut self, engine: &Engine) {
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
    }
}

/// A form row: label (with help on hover) on the left, the field on the right.
fn field_row(ui: &mut Ui, label: &str, help: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_min_height(px(32.0));
        let (r, resp) = ui.allocate_exact_size(vec2(px(250.0), px(30.0)), Sense::hover());
        ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, label, theme::font(14.0, Weight::Regular), theme::LABEL);
        if !help.is_empty() {
            resp.on_hover_text(help);
        }
        add(ui);
    });
}

fn text(ui: &mut Ui, v: &mut String, hint: &str) {
    let w = (ui.available_width() - px(40.0)).min(px(420.0));
    ui.add(egui::TextEdit::singleline(v).hint_text(hint).font(theme::mono(13.5)).margin(vec2(px(8.0), px(5.0))).desired_width(w));
}

fn options(ui: &mut Ui, id: &str, v: &mut String, choices: &[&str]) {
    egui::ComboBox::from_id_salt(id).selected_text(if v.is_empty() { "(none)".to_owned() } else { v.clone() }).width(px(220.0)).show_ui(ui, |ui| {
        for c in choices {
            ui.selectable_value(v, (*c).to_owned(), if c.is_empty() { "(none)" } else { c });
        }
    });
}

fn heading(ui: &mut Ui, title: &str, note: &str) {
    ui.label(RichText::new(title).font(theme::font(17.0, Weight::SemiBold)).color(theme::TEXT));
    if !note.is_empty() {
        ui.label(theme::note(note));
    }
    ui.add_space(px(10.0));
}

pub fn show_dialog(app: &mut App, ctx: &egui::Context) {
    if !app.settings.open {
        return;
    }
    if app.settings.draft.is_none() {
        app.settings.load(&app.engine);
    }
    let yt = lock(&app.engine.youtube).clone();
    let resolved_output = app.engine.output_dir_for(&app.settings.output_dir);
    let (mut save, mut cancel, mut sign_in, mut sign_out) = (false, false, false, false);
    let screen = ctx.content_rect();
    let size = vec2(px(940.0).min(screen.width() - 60.0), px(640.0).min(screen.height() - 80.0));
    let modal = egui::Modal::new(egui::Id::unique("settings-dialog"))
        .frame(egui::Frame::new().fill(theme::PANEL).stroke(Stroke::new(1.0, theme::LINE_2)).corner_radius(8).inner_margin(Margin::ZERO))
        .show(ctx, |ui| {
            // A fixed size: long paths never stretch the dialog.
            ui.set_min_size(size);
            ui.set_max_size(size);
            // Title row.
            theme::row(ui, px(46.0), |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(px(16.0), px(16.0)), Sense::hover());
                theme::paint_icon(ui.painter(), r, Icon::Gear, theme::MUTED);
                ui.label(RichText::new("Settings").font(theme::font(16.0, Weight::SemiBold)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::icon_button(ui, Icon::Close, "Close without saving", theme::MUTED).clicked() {
                        cancel = true;
                    }
                    let path = app.engine.config_path.display().to_string();
                    ui.add(egui::Label::new(theme::m(path.clone(), 12.0, theme::DIM)).truncate()).on_hover_text(path);
                });
            });
            theme::hairline(ui);
            let body_h = ui.available_height() - px(56.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                // Section list.
                ui.allocate_ui_with_layout(vec2(px(200.0), body_h), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(px(200.0));
                    ui.set_height(body_h);
                    ui.painter().rect_filled(ui.max_rect(), 0.0, theme::BAR);
                    ui.add_space(px(8.0));
                    for (sec, icon, label) in SECTIONS {
                        let on = app.settings.section == *sec;
                        let (rect, resp) = ui.allocate_exact_size(vec2(px(200.0), px(34.0)), Sense::click());
                        let p = ui.painter();
                        if on {
                            p.rect_filled(rect.shrink2(vec2(px(6.0), 1.0)), 4.0, theme::TINT_CYAN);
                            p.rect_filled(egui::Rect::from_min_size(rect.left_top() + vec2(px(6.0), px(8.0)), vec2(2.0, rect.height() - px(16.0))), 1.0, theme::CYAN);
                        } else if resp.hovered() {
                            p.rect_filled(rect.shrink2(vec2(px(6.0), 1.0)), 4.0, theme::ELEV);
                        }
                        let color = if on { theme::TEXT } else { theme::MUTED };
                        theme::paint_icon(p, egui::Rect::from_center_size(rect.left_center() + vec2(px(24.0), 0.0), vec2(px(14.0), px(14.0))), *icon, color);
                        p.text(rect.left_center() + vec2(px(40.0), 0.0), egui::Align2::LEFT_CENTER, label, theme::font(14.0, Weight::Regular), color);
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            app.settings.section = *sec;
                        }
                    }
                });
                let (r, _) = ui.allocate_exact_size(vec2(1.0, body_h), Sense::hover());
                ui.painter().rect_filled(r, 0.0, theme::LINE);
                // The section's form.
                ui.allocate_ui_with_layout(vec2(ui.available_width(), body_h), Layout::top_down(Align::Min), |ui| {
                    egui::ScrollArea::vertical().id_salt("settings-body").auto_shrink([false, false]).show(ui, |ui| {
                        egui::Frame::new().inner_margin(Margin::symmetric(px(22.0) as i8, px(16.0) as i8)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            section(app, ui, &resolved_output, &yt, &mut sign_in, &mut sign_out);
                        });
                    });
                });
            });
            // Footer.
            theme::hairline(ui);
            theme::row(ui, px(54.0), |ui| {
                if let Some(e) = &app.settings.error {
                    ui.add(egui::Label::new(RichText::new(e).color(theme::RED_TEXT)).truncate());
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::primary_button(ui, "Save", true).clicked() {
                        save = true;
                    }
                    if theme::ghost_button(ui, "Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        });
    if modal.should_close() {
        cancel = true;
    }
    if sign_in {
        app.engine.youtube_sign_in();
        app.bottom = crate::app::BottomTab::Logs;
    }
    if sign_out {
        app.engine.youtube_sign_out();
    }
    if cancel {
        app.settings.open = false;
        app.settings.draft = None;
    }
    if save {
        let st = &mut app.settings;
        let mut s = st.draft.clone().expect("draft");
        let opt = |v: &str| Some(v.trim().to_owned()).filter(|v| !v.is_empty());
        s.general.output_directory = opt(&st.output_dir).map(Into::into).unwrap_or_else(|| "recordings".into());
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
                    st.error = Some("Start behind live must be a positive number of segments".into());
                    return;
                }
            },
        };
        match app.engine.save_settings(s) {
            Ok(()) => {
                app.settings.open = false;
                app.settings.draft = None;
                app.notify("Settings saved", false);
            }
            Err(e) => app.settings.error = Some(format!("{e:#}")),
        }
    }
}

fn section(app: &mut App, ui: &mut Ui, resolved_output: &std::path::Path, yt: &crate::engine::youtube::YoutubeState, sign_in: &mut bool, sign_out: &mut bool) {
    let st = &mut app.settings;
    let Some(s) = st.draft.as_mut() else { return };
    match st.section {
        Section::Storage => {
            heading(ui, "Storage", "Where recordings go and how they are kept.");
            field_row(ui, "Recordings folder", "A relative path is inside your Videos folder (Videos/KickCapture/...)", |ui| {
                text(ui, &mut st.output_dir, "recordings");
                if theme::icon_button(ui, Icon::Folder, "Open the folder", theme::MUTED).clicked() {
                    crate::engine::open_with_system(&resolved_output.to_string_lossy());
                }
            });
            field_row(ui, "", "", |ui| {
                let p = resolved_output.display().to_string();
                ui.add(egui::Label::new(theme::m(format!("→ {p}"), 12.0, theme::DIM)).truncate()).on_hover_text(p);
            });
            field_row(ui, "Keep segment files", "Keep per-segment files after recording.ts is verified", |ui| {
                ui.checkbox(&mut s.storage.preserve_segments, "");
            });
            field_row(ui, "Build recording.ts while recording", "Instant stop; segment files can be deleted as they go", |ui| {
                ui.checkbox(&mut s.storage.live_assembly, "");
            });
            field_row(ui, "Verify checksums on recovery", "", |ui| {
                ui.checkbox(&mut s.storage.verify_checksums, "");
            });
            field_row(ui, "Sync segments to disk", "Durability over speed", |ui| {
                ui.checkbox(&mut s.storage.fsync_segments, "");
            });
            field_row(ui, "Stop below free space", "e.g. 5GB; 0 turns the guard off", |ui| text(ui, &mut s.storage.min_free_space, "1GB"));
        }
        Section::Recording => {
            heading(ui, "Recording", "Defaults for new recordings and watches.");
            field_row(ui, "Default quality", "best, worst, 1080p60, or a fallback list 1080p60,720p60", |ui| text(ui, &mut s.recording.default_quality, "best"));
            field_row(ui, "Parallel downloads", "1-32", |ui| {
                ui.add(egui::DragValue::new(&mut s.recording.segment_concurrency).range(1..=32));
            });
            field_row(ui, "Retries per segment", "", |ui| {
                ui.add(egui::DragValue::new(&mut s.recording.max_retries).range(0..=100));
            });
            field_row(ui, "Record chat", "Chat helps find moments", |ui| {
                ui.checkbox(&mut s.recording.capture_chat, "");
            });
            field_row(ui, "Low latency", "Fetch Kick prefetch segments early", |ui| {
                ui.checkbox(&mut s.recording.low_latency, "");
            });
            field_row(ui, "Start behind live (segments)", "Empty: capture the backlog the playlist offers", |ui| text(ui, &mut st.live_edge, "backlog"));
            field_row(ui, "Offline grace (s)", "How long a vanished stream is waited for before it counts as ended", |ui| {
                ui.add(egui::DragValue::new(&mut s.recording.offline_grace_seconds).range(10..=3600));
            });
        }
        Section::Ai => {
            heading(ui, "AI (OpenAI)", "Transcription and the moment finder.");
            field_row(ui, "API key", "Stored in config.toml; the OPENAI_API_KEY environment variable wins if set", |ui| {
                ui.add(egui::TextEdit::singleline(&mut st.api_key).password(!st.show_key).hint_text("sk-…").font(theme::mono(13.5)).margin(vec2(px(8.0), px(5.0))).desired_width(px(340.0)));
                ui.checkbox(&mut st.show_key, "show");
            });
            field_row(ui, "Transcription model", "whisper-1: exact word times. diarize: phrase times. Others: text only; KickCapture times it in short pieces.", |ui| {
                options(ui, "stt", &mut s.transcription.model, &["whisper-1", "gpt-4o-transcribe-diarize", "gpt-transcribe", "gpt-4o-transcribe", "gpt-4o-mini-transcribe"]);
            });
            let timing = match kickcapture_openai::timing(&s.transcription.model) {
                kickcapture_openai::Timing::Words => "exact word times",
                kickcapture_openai::Timing::Segments => "phrase times; word times estimated",
                kickcapture_openai::Timing::None => "text only; timed by short pieces, word times estimated",
            };
            field_row(ui, "", "", |ui| {
                ui.label(theme::note(timing));
            });
            field_row(ui, "Language", "ISO-639-1 such as en; empty detects", |ui| text(ui, &mut st.language, "auto"));
            field_row(ui, "Moment finder model", "Reads the transcript with chat and audio markers", |ui| {
                options(ui, "llm", &mut s.highlights.model, &["gpt-6.2-sol", "gpt-6-luna", "gpt-6.1-terra", "gpt-6.2-astra"]);
            });
            field_row(ui, "Reasoning effort", "", |ui| options(ui, "effort", &mut s.highlights.reasoning_effort, &["", "none", "low", "medium", "high", "xhigh"]));
            field_row(ui, "Minutes per request", "Sections overlap by a minute", |ui| {
                ui.add(egui::DragValue::new(&mut s.highlights.section_minutes).range(3..=60));
            });
            field_row(ui, "Clips per hour", "", |ui| {
                ui.add(egui::DragValue::new(&mut s.highlights.clips_per_hour).range(1.0..=60.0).speed(0.5));
            });
            field_row(ui, "Requests at once", "", |ui| {
                ui.add(egui::DragValue::new(&mut s.highlights.concurrency).range(1..=8));
            });
            field_row(ui, "Move cuts to sentence ends", "", |ui| {
                ui.checkbox(&mut s.transcription.snap_to_sentences, "");
            });
        }
        Section::Render => {
            heading(ui, "Rendering", "FFmpeg turns clips into Shorts with captions.");
            field_row(ui, "FFmpeg", "Empty: the one next to the app, else from the PATH", |ui| text(ui, &mut st.ffmpeg, "bundled / PATH"));
            field_row(ui, "Format", "", |ui| options(ui, "fmt", &mut s.render.format, &["short", "wide", "both"]));
            field_row(ui, "9:16 layout", "blur: whole frame over a blurred copy; crop: a slice; split: facecam over gameplay", |ui| {
                options(ui, "layout", &mut s.render.layout, &["blur", "crop", "split"]);
            });
            field_row(ui, "Captions", "", |ui| {
                ui.checkbox(&mut s.render.captions, "");
            });
            field_row(ui, "Highlight colour", "#RRGGBB", |ui| text(ui, &mut s.render.highlight_color, "#FFD400"));
            field_row(ui, "Caption font", "", |ui| text(ui, &mut s.render.caption_font, "Arial"));
            field_row(ui, "Words on screen", "", |ui| {
                ui.add(egui::DragValue::new(&mut s.render.words_per_caption).range(1..=8));
            });
            field_row(ui, "Quality (CRF)", "Lower is better; 18-23 typical", |ui| {
                ui.add(egui::DragValue::new(&mut s.render.crf).range(0..=51));
            });
            field_row(ui, "Encoder preset", "", |ui| options(ui, "preset", &mut s.render.preset, &["ultrafast", "veryfast", "faster", "fast", "medium", "slow"]));
            field_row(ui, "Hook on screen (s)", "The model's hook at the top; 0 = off", |ui| {
                ui.add(egui::DragValue::new(&mut s.render.hook_seconds).range(0.0..=10.0).speed(0.1));
            });
        }
        Section::Layouts => {
            heading(ui, "Channel layouts", "9:16 framing per channel. Regions are x,y,w,h as fractions of the 16:9 frame (top-right facecam: 0.75,0,0.25,0.33).");
            let mut remove = None;
            for (name, c) in s.render.channels.iter_mut() {
                ui.horizontal(|ui| {
                    ui.add_sized([px(120.0), px(28.0)], egui::Label::new(theme::m(name.clone(), 13.5, theme::TEXT)));
                    let mut layout = c.layout.clone().unwrap_or_default();
                    egui::ComboBox::from_id_salt(format!("cl-{name}")).selected_text(if layout.is_empty() { "default" } else { &layout }).width(px(110.0)).show_ui(ui, |ui| {
                        for v in ["", "blur", "crop", "split"] {
                            ui.selectable_value(&mut layout, v.to_owned(), if v.is_empty() { "default" } else { v });
                        }
                    });
                    c.layout = Some(layout).filter(|l| !l.is_empty());
                    let mut cam = c.facecam.clone().unwrap_or_default();
                    ui.add(egui::TextEdit::singleline(&mut cam).hint_text("facecam x,y,w,h").desired_width(px(150.0)).font(theme::mono(12.5)));
                    c.facecam = Some(cam).filter(|v| !v.trim().is_empty());
                    let mut game = c.gameplay.clone().unwrap_or_default();
                    ui.add(egui::TextEdit::singleline(&mut game).hint_text("gameplay x,y,w,h").desired_width(px(150.0)).font(theme::mono(12.5)));
                    c.gameplay = Some(game).filter(|v| !v.trim().is_empty());
                    if theme::icon_button(ui, Icon::Close, "Remove", theme::MUTED).clicked() {
                        remove = Some(name.clone());
                    }
                });
            }
            if let Some(r) = remove {
                s.render.channels.remove(&r);
            }
            ui.add_space(px(8.0));
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut st.new_channel).hint_text("channel").desired_width(px(160.0)).margin(vec2(px(8.0), px(5.0))));
                if theme::ghost_button(ui, "Add layout").clicked() && !st.new_channel.trim().is_empty() {
                    s.render.channels.insert(st.new_channel.trim().to_lowercase(), ChannelRender { layout: Some("split".into()), ..ChannelRender::default() });
                    st.new_channel.clear();
                }
            });
        }
        Section::Youtube => {
            heading(ui, "YouTube", "Publishing is always started by you.");
            field_row(ui, "OAuth client id", "A Desktop app client from your Google Cloud project with the YouTube Data API v3", |ui| text(ui, &mut st.client_id, "….apps.googleusercontent.com"));
            field_row(ui, "OAuth client secret", "", |ui| {
                ui.add(egui::TextEdit::singleline(&mut st.client_secret).password(true).margin(vec2(px(8.0), px(5.0))).desired_width(px(420.0)));
            });
            field_row(ui, "Account", "", |ui| {
                if yt.signed_in {
                    ui.label(RichText::new(format!("signed in{}", yt.since.as_ref().map(|d| format!(" since {d}")).unwrap_or_default())).color(theme::GREEN));
                    if theme::ghost_button(ui, "Sign out").clicked() {
                        *sign_out = true;
                    }
                } else if theme::primary_button(ui, "Sign in with Google", yt.client).on_disabled_hover_text("Save an OAuth client id and secret first").clicked() {
                    *sign_in = true;
                }
            });
            field_row(ui, "Default visibility", "", |ui| {
                let mut p = s.youtube.privacy.as_str().to_owned();
                options(ui, "privacy", &mut p, &["private", "unlisted", "public"]);
                s.youtube.privacy = p.parse().unwrap_or(Privacy::Private);
            });
            field_row(ui, "Clip title", "{headline} {channel} {title} {category} {date} {time} {clip} {summary}", |ui| text(ui, &mut s.youtube.clip_title_template, "{headline} | {channel}"));
            field_row(ui, "Clip description", "", |ui| {
                ui.add(egui::TextEdit::multiline(&mut s.youtube.clip_description_template).desired_rows(3).desired_width(px(420.0)));
            });
            field_row(ui, "#Shorts on vertical uploads", "", |ui| {
                ui.checkbox(&mut s.youtube.shorts_hashtag, "");
            });
            field_row(ui, "Category id", "20 Gaming, 22 People & Blogs, 24 Entertainment", |ui| text(ui, &mut s.youtube.category_id, "20"));
        }
        Section::Network => {
            heading(ui, "Network", "");
            field_row(ui, "Connect timeout (s)", "", |ui| {
                ui.add(egui::DragValue::new(&mut s.network.connect_timeout_seconds).range(1..=120));
            });
            field_row(ui, "Request timeout (s)", "", |ui| {
                ui.add(egui::DragValue::new(&mut s.network.request_timeout_seconds).range(1..=600));
            });
            field_row(ui, "Live previews", "One small FFmpeg decoder per recording in the grid", |ui| {
                ui.checkbox(&mut app.prefs.previews, "");
            });
        }
    }
}
