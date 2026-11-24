//! Dialogs: Record / Watch (qualities + every recording option), Clip it,
//! Recover, Render, Publish, and the transcript window.

use std::{path::PathBuf, time::Duration};

use eframe::egui::{self, Id, Margin, RichText, Stroke, Ui};
use kickcapture_core::{
    config::Privacy,
    util::{format_hms, parse_duration, parse_size, secs_f64},
};
use kickcapture_pipeline::{
    highlights::MomentOptions,
    render::{LayoutOverrides, RenderRequest, formats},
};

use crate::{
    app::{App, BottomTab},
    engine::{
        ChannelStatus, Engine, jobs::ClipPipelineOptions, lock, slots::RecordRequest, youtube::PublishRequest,
    },
    theme::{self, px, Weight},
};

#[derive(Debug, Default)]
pub struct Dialogs {
    pub record: Option<RecordDialog>,
    pub clip: Option<ClipDialog>,
    pub recover: Option<PathBuf>,
    pub render: Option<RenderDialog>,
    pub publish: Option<PublishDialog>,
    pub transcript: Option<TranscriptView>,
}

/// The "Show transcript" window of a recording (its whole-stream
/// transcript, one timed phrase per row).
#[derive(Debug)]
pub struct TranscriptView {
    pub dir: PathBuf,
    /// Loaded once when opened.
    pub transcript: Result<Option<kickcapture_clips::stream::StreamTranscript>, String>,
    pub filter: String,
}

#[derive(Debug)]
pub struct RecordDialog {
    pub watch: bool,
    pub channel: String,
    pub qualities: Vec<(String, String)>,
    pub quality: String,
    pub duration: String,
    pub max_size: String,
    pub low_latency: bool,
    pub live_edge: String,
    pub chat: bool,
    pub assemble: bool,
    pub delete_segments: bool,
    pub concurrency: String,
    pub interval: String,
    pub error: Option<String>,
}

#[derive(Debug)]
pub struct ClipDialog {
    pub dir: PathBuf,
    pub ai: bool,
    pub render: bool,
    pub replace: bool,
    pub has_clips: bool,
    pub max: String,
    pub model: String,
    pub transcribe_model: String,
    pub reanalyze: bool,
}

#[derive(Debug)]
pub struct RenderDialog {
    pub target: PathBuf,
    pub approved: bool,
    pub format: String,
    pub layout: String,
    pub facecam: String,
    pub captions: bool,
    pub force: bool,
    pub error: Option<String>,
}

#[derive(Debug)]
pub struct PublishDialog {
    pub clip: PathBuf,
    pub title: String,
    pub privacy: Privacy,
    pub file: String,
}

impl Dialogs {
    pub fn open_record(&mut self, engine: &Engine, channel: &str, watch: bool) {
        let s = engine.settings();
        let qualities = lock(&engine.channels)
            .iter()
            .find(|c| c.name == channel)
            .and_then(|c| match &c.status {
                ChannelStatus::Live { qualities, .. } => Some(qualities.iter().filter(|q| q.has_video).map(|q| (q.name.clone(), q.label.clone())).collect()),
                _ => None,
            })
            .unwrap_or_default();
        self.record = Some(RecordDialog {
            watch,
            channel: channel.to_owned(),
            qualities,
            quality: s.recording.default_quality.clone(),
            duration: String::new(),
            max_size: String::new(),
            low_latency: s.recording.low_latency,
            live_edge: s.recording.live_edge.map(|n| n.to_string()).unwrap_or_default(),
            chat: s.recording.capture_chat,
            assemble: true,
            delete_segments: !s.storage.preserve_segments,
            concurrency: s.recording.segment_concurrency.to_string(),
            interval: "60s".into(),
            error: None,
        });
    }

    pub fn open_clip(&mut self, dir: &std::path::Path) {
        let has_clips = dir.join(kickcapture_clips::CLIPS_DIR).exists();
        self.clip = Some(ClipDialog {
            dir: dir.to_path_buf(),
            ai: true,
            render: true,
            replace: false,
            has_clips,
            max: String::new(),
            model: String::new(),
            transcribe_model: String::new(),
            reanalyze: false,
        });
    }

    pub fn open_transcript(&mut self, dir: &std::path::Path) {
        let transcript = kickcapture_clips::stream::StreamTranscript::load(dir).map_err(|e| e.to_string());
        self.transcript = Some(TranscriptView { dir: dir.to_path_buf(), transcript, filter: String::new() });
    }

    pub fn open_recover(&mut self, dir: &std::path::Path) {
        self.recover = Some(dir.to_path_buf());
    }

    pub fn open_render(&mut self, target: &std::path::Path, approved: bool) {
        self.render = Some(RenderDialog {
            target: target.to_path_buf(),
            approved,
            format: "short".into(),
            layout: String::new(),
            facecam: String::new(),
            captions: true,
            force: false,
            error: None,
        });
    }

    pub fn open_publish(&mut self, clip: &std::path::Path, title: String, privacy: Privacy) {
        self.publish = Some(PublishDialog { clip: clip.to_path_buf(), title, privacy, file: "auto".into() });
    }
}

fn modal_frame() -> egui::Frame {
    egui::Frame::new().fill(theme::ELEV).stroke(Stroke::new(1.0, theme::LINE_3)).corner_radius(10).inner_margin(Margin::same(20))
}

/// The button row at the bottom of a dialog: right-aligned, the first
/// button added (the main action) on the far right, like Settings.
fn footer(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.add_space(px(6.0));
    theme::row(ui, px(34.0), |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = px(8.0);
            add(ui);
        });
    });
}

fn field(ui: &mut Ui, label: &str, hint: &str, value: &mut String, help: &str) {
    ui.label(RichText::new(label).font(theme::font(12.0, Weight::SemiBold)).color(theme::TEXT_2));
    ui.add(egui::TextEdit::singleline(value).hint_text(hint).font(theme::mono(12.5)).desired_width(f32::INFINITY));
    if !help.is_empty() {
        ui.label(RichText::new(help).font(theme::font(11.0, Weight::Regular)).color(theme::DIM));
    }
    ui.add_space(px(4.0));
}

pub fn show(app: &mut App, ctx: &egui::Context) {
    record_dialog(app, ctx);
    clip_dialog(app, ctx);
    recover_dialog(app, ctx);
    render_dialog(app, ctx);
    publish_dialog(app, ctx);
    transcript_window(app, ctx);
}

fn transcript_window(app: &mut App, ctx: &egui::Context) {
    let Some(v) = app.dialogs.transcript.as_mut() else { return };
    let mut open = true;
    let screen = ctx.content_rect();
    egui::Window::new(RichText::new(format!("Transcript · {}", crate::engine::jobs::short_name(&v.dir))).font(theme::font(14.0, Weight::SemiBold)))
        .id(Id::unique("transcript-window"))
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size([px(760.0).min(screen.width() * 0.8), px(560.0).min(screen.height() * 0.8)])
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(screen.center())
        .frame(modal_frame())
        .show(ctx, |ui| {
            let t = match &v.transcript {
                Err(e) => {
                    ui.label(RichText::new(e).color(theme::RED_TEXT));
                    return;
                }
                Ok(None) => {
                    ui.label(RichText::new("This recording has no transcript yet. Clip it with AI to make one.").color(theme::MUTED));
                    return;
                }
                Ok(Some(t)) => t,
            };
            // Phrases when the model gave them; else the words in one block.
            let rows: Vec<(f64, String)> = if t.phrases.is_empty() {
                vec![(0.0, t.words.iter().map(|w| w.word.trim()).collect::<Vec<_>>().join(" "))]
            } else {
                t.phrases.iter().map(|p| (p.start, p.text.trim().to_owned())).collect()
            };
            ui.horizontal(|ui| {
                let lang = t.language.as_deref().map(|l| format!(" · {l}")).unwrap_or_default();
                let est = if t.estimated { " · times estimated" } else { "" };
                ui.label(theme::m(format!("{}{lang} · {} phrases{est}", t.model, t.phrases.len()), 12.0, theme::MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::small_button(ui, "Copy").on_hover_text("Copy the whole transcript").clicked() {
                        let text = rows.iter().map(|(at, s)| format!("[{}] {s}", format_hms(secs_f64(*at)))).collect::<Vec<_>>().join("\n");
                        ui.ctx().copy_text(text);
                    }
                    ui.add(egui::TextEdit::singleline(&mut v.filter).hint_text("search").desired_width(px(200.0)).font(theme::mono(12.5)));
                });
            });
            ui.add_space(px(6.0));
            let filter = v.filter.to_lowercase();
            egui::ScrollArea::vertical().id_salt("transcript-rows").auto_shrink([false, false]).show(ui, |ui| {
                let mut shown = 0;
                for (at, text) in rows.iter().filter(|(_, s)| filter.is_empty() || s.to_lowercase().contains(&filter)) {
                    shown += 1;
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = px(14.0);
                        ui.label(theme::m(format_hms(secs_f64(*at)), 12.5, theme::CYAN_DIM));
                        ui.add(egui::Label::new(RichText::new(text).font(theme::font(13.5, Weight::Regular)).color(theme::TEXT_2)).wrap());
                    });
                }
                if shown == 0 {
                    ui.label(RichText::new("Nothing matches.").color(theme::MUTED));
                }
            });
        });
    if !open {
        app.dialogs.transcript = None;
    }
}

fn record_dialog(app: &mut App, ctx: &egui::Context) {
    let Some(d) = app.dialogs.record.as_mut() else { return };
    let mut close = false;
    let mut submit = false;
    let r = egui::Modal::new(Id::unique("record-dialog")).frame(modal_frame()).show(ctx, |ui| {
        ui.set_width(px(460.0));
        theme::section_label(ui, if d.watch { "Watch channel" } else { "Record" });
        ui.label(RichText::new(&d.channel).font(theme::font(20.0, Weight::Bold)));
        if d.watch {
            ui.label(RichText::new("Records every broadcast: whenever the channel goes live (and a slot is free), then waits for the next one.").color(theme::MUTED));
        }
        ui.add_space(px(10.0));
        theme::section_label(ui, "Quality");
        ui.add_space(px(2.0));
        ui.horizontal_wrapped(|ui| {
            for q in ["best", "worst"] {
                if theme::chip(ui, q, d.quality == q).clicked() {
                    d.quality = q.into();
                }
            }
            for (name, label) in d.qualities.clone() {
                if theme::chip(ui, &name, d.quality == name).on_hover_text(label).clicked() {
                    d.quality = name;
                }
            }
        });
        if d.qualities.is_empty() && !d.watch {
            ui.label(RichText::new("The channel's qualities appear once it is seen live; `best` always works.").font(theme::font(11.0, Weight::Regular)).color(theme::DIM));
        }
        ui.add(egui::TextEdit::singleline(&mut d.quality).font(theme::mono(12.5)).desired_width(f32::INFINITY))
            .on_hover_text("best, worst, a name such as 1080p60, or a fallback list like 1080p60,720p60");
        ui.add_space(px(10.0));
        ui.columns(2, |cols| {
            field(&mut cols[0], "Stop after (duration)", "e.g. 02:00:00 or 90m", &mut d.duration, if d.watch { "per file; the next file follows" } else { "empty: until the stream ends" });
            field(&mut cols[1], "Stop at (size)", "e.g. 20GB", &mut d.max_size, "empty: no limit");
            field(&mut cols[0], "Start behind live by", "segments, e.g. 3", &mut d.live_edge, "empty: capture the ~30 s backlog");
            field(&mut cols[1], "Parallel downloads", "1-32", &mut d.concurrency, "");
        });
        ui.checkbox(&mut d.chat, "Record chat (used to find moments)");
        ui.checkbox(&mut d.low_latency, "Low latency (fetch prefetch segments early)");
        ui.checkbox(&mut d.assemble, "Assemble recording.ts");
        ui.checkbox(&mut d.delete_segments, "Delete segment files once they are in recording.ts");
        if d.watch {
            ui.add_space(px(4.0));
            field(ui, "Check every", "e.g. 60s, 2m", &mut d.interval, "how often an offline channel is checked (at least 10 s)");
        }
        if let Some(e) = &d.error {
            ui.label(RichText::new(e).color(theme::RED_TEXT));
        }
        ui.add_space(px(10.0));
        footer(ui, |ui| {
            if theme::primary_button(ui, if d.watch { "Start watching" } else { "Start recording" }, true).clicked() {
                submit = true;
            }
            if theme::ghost_button(ui, "Cancel").clicked() {
                close = true;
            }
        });
    });
    if r.should_close() {
        close = true;
    }
    if submit {
        let d = app.dialogs.record.as_mut().expect("open");
        let s = app.engine.settings();
        let mut req = RecordRequest::new(&d.channel, &s);
        let parsed = (|| -> anyhow::Result<Duration> {
            req.quality = if d.quality.trim().is_empty() { "best".into() } else { d.quality.trim().to_owned() };
            req.max_duration = (!d.duration.trim().is_empty()).then(|| parse_duration(d.duration.trim())).transpose()?;
            req.max_size = (!d.max_size.trim().is_empty()).then(|| parse_size(d.max_size.trim())).transpose()?;
            req.live_edge = (!d.live_edge.trim().is_empty()).then(|| d.live_edge.trim().parse::<u32>()).transpose()?.filter(|n| *n > 0);
            req.concurrency = (!d.concurrency.trim().is_empty()).then(|| d.concurrency.trim().parse::<usize>()).transpose()?;
            req.low_latency = d.low_latency;
            req.capture_chat = d.chat;
            req.assemble = d.assemble;
            req.delete_segments = d.delete_segments;
            Ok(if d.watch { parse_duration(d.interval.trim())? } else { Duration::ZERO })
        })();
        match parsed {
            Err(e) => d.error = Some(e.to_string()),
            Ok(interval) => {
                let watch = d.watch;
                let result = if watch {
                    if interval < kickcapture_pipeline::watch::MIN_INTERVAL {
                        Err(anyhow::anyhow!("check at most every 10 s"))
                    } else {
                        app.engine.start_watch_with(req, interval);
                        Ok(())
                    }
                } else {
                    app.engine.start_recording(req)
                };
                match result {
                    Ok(()) => close = true,
                    Err(e) => app.dialogs.record.as_mut().expect("open").error = Some(e.to_string()),
                }
            }
        }
    }
    if close {
        app.dialogs.record = None;
    }
}

fn clip_dialog(app: &mut App, ctx: &egui::Context) {
    let Some(d) = app.dialogs.clip.as_mut() else { return };
    let mut close = false;
    let mut start = false;
    let s = app.engine.settings();
    let has_key = s.openai.api_key().is_some();
    let r = egui::Modal::new(Id::unique("clip-dialog")).frame(modal_frame()).show(ctx, |ui| {
        ui.set_width(px(480.0));
        theme::section_label(ui, "Clip it");
        ui.label(RichText::new(crate::engine::jobs::short_name(&d.dir)).font(theme::font(18.0, Weight::Bold)));
        ui.add_space(px(6.0));
        for (i, step) in ["Transcribe the whole stream (OpenAI, in chunks; resumable)", "Find the moments: funny, reactions, hype, stories, hot takes, serious talk...", "Cut the clips (lossless, sentence-aligned, with subtitles)", "Render 9:16 Shorts with captions (FFmpeg)"].iter().enumerate() {
            let on = match i {
                0 | 1 => d.ai,
                3 => d.render,
                _ => true,
            };
            ui.label(RichText::new(format!("{}. {step}", i + 1)).color(if on { theme::TEXT_2 } else { theme::DIM }));
        }
        ui.add_space(px(8.0));
        ui.checkbox(&mut d.ai, "Use AI (transcript + language model). Off: loudness and chat only");
        ui.checkbox(&mut d.render, "Render Shorts at the end");
        if d.has_clips {
            ui.checkbox(&mut d.replace, RichText::new("Replace the existing clips (your reviews of them are lost)").color(theme::AMBER));
        }
        if d.ai {
            ui.checkbox(&mut d.reanalyze, "Ask the model again (ignore its saved answers)");
            ui.columns(2, |cols| {
                field(&mut cols[0], "Language model", &s.highlights.model, &mut d.model, "");
                field(&mut cols[1], "Transcription model", &s.transcription.model, &mut d.transcribe_model, "");
            });
            if !has_key {
                ui.label(RichText::new("No OpenAI API key: set it in Settings, or turn AI off.").color(theme::AMBER));
            }
        }
        field(ui, "At most (clips)", "default: about 8 per hour", &mut d.max, "");
        ui.add_space(px(8.0));
        footer(ui, |ui| {
            let ok = (!d.has_clips || d.replace) && (!d.ai || has_key);
            if theme::primary_button(ui, "Start", ok).clicked() {
                start = true;
            }
            if theme::ghost_button(ui, "Cancel").clicked() {
                close = true;
            }
            if d.has_clips && !d.replace {
                ui.add(egui::Label::new(RichText::new("Tick Replace to make new clips.").font(theme::font(12.0, Weight::Regular)).color(theme::MUTED)).truncate());
            }
        });
    });
    if r.should_close() {
        close = true;
    }
    if start {
        let d = app.dialogs.clip.take().expect("open");
        let some = |s: &str| Some(s.trim().to_owned()).filter(|s| !s.is_empty());
        let opts = ClipPipelineOptions {
            ai: d.ai,
            replace: d.replace,
            render: d.render,
            moments: MomentOptions { model: some(&d.model), transcribe_model: some(&d.transcribe_model), reanalyze: d.reanalyze },
            max: d.max.trim().parse().ok(),
        };
        app.engine.clip_job(&d.dir, opts);
        app.bottom = BottomTab::Logs;
        close = false;
    }
    if close {
        app.dialogs.clip = None;
    }
}

fn recover_dialog(app: &mut App, ctx: &egui::Context) {
    let Some(dir) = app.dialogs.recover.clone() else { return };
    let mut close = false;
    let r = egui::Modal::new(Id::unique("recover-dialog")).frame(modal_frame()).show(ctx, |ui| {
        ui.set_width(px(440.0));
        theme::section_label(ui, "Recover");
        ui.label(RichText::new(crate::engine::jobs::short_name(&dir)).font(theme::font(18.0, Weight::Bold)));
        ui.label(RichText::new("Repairs the recording from its journal (checksums, leftovers), then resumes it if the stream is still live, or assembles what was captured.").color(theme::MUTED));
        ui.add_space(px(10.0));
        footer(ui, |ui| {
            if theme::primary_button(ui, "Recover and resume", true).clicked() {
                app.engine.recover_job(&dir, false);
                app.bottom = BottomTab::Logs;
                close = true;
            }
            if theme::ghost_button(ui, "Repair only").on_hover_text("Do not reconnect to the stream").clicked() {
                app.engine.recover_job(&dir, true);
                app.bottom = BottomTab::Logs;
                close = true;
            }
            if theme::ghost_button(ui, "Cancel").clicked() {
                close = true;
            }
        });
    });
    if r.should_close() || close {
        app.dialogs.recover = None;
    }
}

fn render_dialog(app: &mut App, ctx: &egui::Context) {
    let Some(d) = app.dialogs.render.as_mut() else { return };
    let mut close = false;
    let mut start = false;
    let r = egui::Modal::new(Id::unique("render-dialog")).frame(modal_frame()).show(ctx, |ui| {
        ui.set_width(px(440.0));
        theme::section_label(ui, "Render");
        ui.label(RichText::new(crate::engine::jobs::short_name(&d.target)).font(theme::font(18.0, Weight::Bold)));
        ui.add_space(px(6.0));
        theme::section_label(ui, "Format");
        ui.horizontal(|ui| {
            for (f, label) in [("short", "9:16 Short"), ("wide", "16:9"), ("both", "Both")] {
                if theme::chip(ui, label, d.format == f).clicked() {
                    d.format = f.into();
                }
            }
        });
        ui.add_space(px(4.0));
        theme::section_label(ui, "9:16 layout");
        ui.horizontal(|ui| {
            for (l, label) in [("", "Channel default"), ("blur", "Blurred background"), ("crop", "Crop"), ("split", "Facecam + gameplay")] {
                if theme::chip(ui, label, d.layout == l).clicked() {
                    d.layout = l.into();
                }
            }
        });
        if d.layout == "split" {
            field(ui, "Facecam region", "x,y,w,h e.g. 0.75,0,0.25,0.33", &mut d.facecam, "fractions of the 16:9 frame; or set it per channel in Settings");
        }
        ui.checkbox(&mut d.captions, "Burn in captions (word highlight)");
        ui.checkbox(&mut d.approved, "Only clips marked keep");
        ui.checkbox(&mut d.force, "Render again even if up to date");
        if let Some(e) = &d.error {
            ui.label(RichText::new(e).color(theme::RED_TEXT));
        }
        ui.add_space(px(8.0));
        footer(ui, |ui| {
            if theme::primary_button(ui, "Render", true).clicked() {
                start = true;
            }
            if theme::ghost_button(ui, "Cancel").clicked() {
                close = true;
            }
        });
    });
    if r.should_close() {
        close = true;
    }
    if start {
        let s = app.engine.settings();
        let d = app.dialogs.render.as_mut().expect("open");
        let req = (|| -> anyhow::Result<RenderRequest> {
            let mut req = RenderRequest::from_settings(&s.render)?;
            req.formats = formats(&d.format)?;
            req.captions = d.captions;
            req.force = d.force;
            req.layout = LayoutOverrides {
                layout: Some(d.layout.clone()).filter(|l| !l.is_empty()),
                facecam: Some(d.facecam.trim().to_owned()).filter(|f| !f.is_empty()),
                gameplay: None,
            };
            Ok(req)
        })();
        match req {
            Ok(req) => {
                app.engine.render_job(&d.target, d.approved, req);
                app.bottom = BottomTab::Logs;
                close = true;
            }
            Err(e) => d.error = Some(e.to_string()),
        }
    }
    if close {
        app.dialogs.render = None;
    }
}

fn publish_dialog(app: &mut App, ctx: &egui::Context) {
    let Some(d) = app.dialogs.publish.as_mut() else { return };
    let mut close = false;
    let yt = lock(&app.engine.youtube).clone();
    let r = egui::Modal::new(Id::unique("publish-dialog")).frame(modal_frame()).show(ctx, |ui| {
        ui.set_width(px(440.0));
        theme::section_label(ui, "Publish to YouTube");
        ui.label(RichText::new(&d.title).font(theme::font(16.0, Weight::Bold)));
        ui.add_space(px(6.0));
        theme::section_label(ui, "Visibility");
        ui.horizontal(|ui| {
            for p in [Privacy::Private, Privacy::Unlisted, Privacy::Public] {
                if theme::chip(ui, p.as_str(), d.privacy == p).clicked() {
                    d.privacy = p;
                }
            }
        });
        theme::section_label(ui, "File");
        ui.horizontal(|ui| {
            for (f, label) in [("auto", "Newest render"), ("short", "short.mp4"), ("wide", "wide.mp4"), ("raw", "clip.ts")] {
                if theme::chip(ui, label, d.file == f).clicked() {
                    d.file = f.into();
                }
            }
        });
        ui.label(RichText::new("A 9:16 video of up to 3 minutes becomes a Short; #Shorts is added to its description.").font(theme::font(11.5, Weight::Regular)).color(theme::DIM));
        ui.add_space(px(8.0));
        if !yt.signed_in {
            ui.label(RichText::new(if yt.client { "Sign in to YouTube first (Settings)." } else { "Set up a YouTube OAuth client in Settings first." }).color(theme::AMBER));
        }
        footer(ui, |ui| {
            if theme::primary_button(ui, "Publish", yt.signed_in).clicked() {
                app.engine.publish_job(&d.clip, PublishRequest { privacy: d.privacy, file: d.file.clone() });
                app.bottom = BottomTab::Logs;
                close = true;
            }
            if theme::ghost_button(ui, "Cancel").clicked() {
                close = true;
            }
        });
    });
    if r.should_close() || close {
        app.dialogs.publish = None;
    }
}
