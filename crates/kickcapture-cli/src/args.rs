use std::path::PathBuf;

use clap::{ArgAction, Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "kickcapture",
    version,
    about = "Record Kick livestreams directly from their HLS delivery - no FFmpeg, no screen capture.",
    long_about = None,
    propagate_version = true
)]
pub struct Cli {
    /// Configuration file (default: <config dir>/kickcapture/config.toml).
    #[arg(long, global = true, env = "KICKCAPTURE_CONFIG", value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Increase log verbosity (-v debug, -vv trace).
    #[arg(short, long, global = true, action = ArgAction::Count)]
    pub verbose: u8,

    /// Only print warnings and errors.
    #[arg(long, global = true, conflicts_with = "verbose")]
    pub quiet: bool,

    /// Write detailed diagnostic logs to this file.
    #[arg(long, global = true, value_name = "PATH")]
    pub log_file: Option<PathBuf>,

    /// Do not print the banner.
    #[arg(long, global = true)]
    pub no_banner: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Record a live channel until it ends or you press Ctrl+C.
    Record(RecordArgs),
    /// Wait for channels to go live and record every broadcast automatically.
    Watch(WatchArgs),
    /// List the qualities a live channel currently offers.
    Qualities(SourceArgs),
    /// Inspect a recording directory or a .ts / .mp4 file.
    Inspect(InspectArgs),
    /// Repair, resume and finalize an interrupted recording.
    Recover(RecoverArgs),
    /// Find highlight moments in a recording and cut them into clips/.
    Clips(ClipsArgs),
    /// Transcribe clips, or whole streams (--full), with the OpenAI API.
    Transcribe(TranscribeArgs),
    /// Review a recording's clips in your browser: watch, keep or discard, edit titles.
    Review(ReviewArgs),
    /// Render clips with FFmpeg: burned-in captions, 9:16 for Shorts.
    Render(RenderArgs),
    /// Upload a recording or clips you reviewed to YouTube (resumable).
    Publish(PublishArgs),
    /// Sign in to or out of YouTube.
    #[command(subcommand)]
    Youtube(YoutubeCommand),
    /// Show or create the configuration file.
    #[command(subcommand)]
    Config(ConfigCommand),
}

#[derive(Debug, Args)]
pub struct SourceArgs {
    /// Kick channel name or URL (e.g. `xqc`, `https://kick.com/xqc`), or a
    /// direct .m3u8 URL.
    pub source: String,
}

/// Options shared by `record` and `watch`.
#[derive(Debug, Args)]
pub struct RecordingFlags {
    /// `best`, `worst`, a name such as `1080p60`, or an explicit fallback
    /// list like `1080p60,720p60`. Never silently downgrades.
    #[arg(short = 'q', long, value_name = "QUALITY")]
    pub quality: Option<String>,

    /// Output directory (recordings are stored in <output>/<channel>/<timestamp>/).
    #[arg(short, long, value_name = "DIR")]
    pub output: Option<PathBuf>,

    /// Stop after this much media, e.g. `02:00:00` or `90m` (per recording).
    #[arg(short, long, value_name = "DURATION")]
    pub duration: Option<String>,

    /// Stop after this many bytes, e.g. `20GB` or `500MiB` (per recording).
    #[arg(long, value_name = "SIZE")]
    pub max_size: Option<String>,

    /// Start N segments behind the live edge instead of capturing the
    /// backlog the playlist still offers (Kick keeps roughly 30 s).
    #[arg(long, value_name = "N")]
    pub live_edge: Option<u32>,

    /// Fetch Kick EXT-X-PREFETCH segments early (low-latency mode).
    #[arg(long)]
    pub low_latency: bool,

    /// Maximum concurrent segment downloads (1-32).
    #[arg(long, value_name = "N")]
    pub concurrency: Option<usize>,

    /// Stop cleanly when free disk space drops below this (e.g. `5GB`, `0` = off).
    #[arg(long, value_name = "SIZE")]
    pub min_free_space: Option<String>,

    /// Keep segments only; do not assemble recording.ts at the end.
    #[arg(long)]
    pub no_assemble: bool,

    /// Delete per-segment files after the assembled recording is verified.
    #[arg(long)]
    pub delete_segments: bool,

    /// Do not record the channel's chat (chat.ndjson, used for clip detection).
    #[arg(long)]
    pub no_chat: bool,
}

#[derive(Debug, Args)]
pub struct RecordArgs {
    #[command(flatten)]
    pub source: SourceArgs,

    #[command(flatten)]
    pub flags: RecordingFlags,
}

#[derive(Debug, Args)]
pub struct WatchArgs {
    /// One or more Kick channel names or URLs.
    #[arg(required = true, num_args = 1..)]
    pub channels: Vec<String>,

    /// How often to check offline channels, e.g. `60s`, `2m`.
    #[arg(short, long, value_name = "DURATION", default_value = "60s")]
    pub interval: String,

    #[command(flatten)]
    pub flags: RecordingFlags,
}

#[derive(Debug, Args)]
pub struct InspectArgs {
    /// Recording directory, recording.ts or recording.mp4.
    pub path: PathBuf,

    /// Re-hash every segment of a recording directory against its journal.
    #[arg(long)]
    pub verify: bool,
}

#[derive(Debug, Args)]
pub struct RecoverArgs {
    /// Recording directory (recordings/<channel>/<timestamp>).
    pub dir: PathBuf,

    /// Only repair and assemble; do not reconnect to the stream.
    #[arg(long)]
    pub no_resume: bool,

    /// Playlist URL to resume a recording made from a direct .m3u8 URL
    /// (such URLs contain credentials and are never stored).
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,

    /// Quality to resume with (default: the recording's original quality).
    #[arg(short = 'q', long, value_name = "QUALITY")]
    pub quality: Option<String>,

    /// Delete per-segment files after the assembled recording is verified.
    #[arg(long)]
    pub delete_segments: bool,
}

#[derive(Debug, Args)]
pub struct ClipsArgs {
    /// Recording directory (recordings/<channel>/<timestamp>).
    pub dir: PathBuf,

    /// Only list the clips already made.
    #[arg(long)]
    pub list: bool,

    /// Replace existing clips (by default they are kept, since you may have reviewed them).
    #[arg(long)]
    pub force: bool,

    /// At most this many clips (default: about 6 per hour, at least 3).
    #[arg(long, value_name = "N")]
    pub max: Option<usize>,

    /// Minimum score 0-6 (default 2: clearly above normal; lower finds more).
    #[arg(long, value_name = "SCORE")]
    pub min_score: Option<f32>,

    /// Minimum distance between two clips, e.g. `60s`.
    #[arg(long, value_name = "DURATION", default_value = "60s")]
    pub min_gap: String,

    /// Footage kept before the moment, e.g. `20s` (the setup).
    #[arg(long, value_name = "DURATION", default_value = "20s")]
    pub before: String,

    /// Footage kept after the moment, e.g. `10s`.
    #[arg(long, value_name = "DURATION", default_value = "10s")]
    pub after: String,

    /// How long after a moment chat reacts (stream delay + reading), e.g. `6s`.
    #[arg(long, value_name = "DURATION", default_value = "6s")]
    pub chat_lag: String,

    /// Let a language model pick the moments from the whole-stream transcript
    /// (made first if missing) plus chat and audio: funny, reactions, hype,
    /// stories, hot takes, serious talk, ... with titles. Needs OPENAI_API_KEY.
    #[arg(long)]
    pub ai: bool,

    /// With --ai: the language model (default: highlights.model).
    #[arg(long, value_name = "MODEL", requires = "ai")]
    pub model: Option<String>,

    /// With --ai: the transcription model when the stream still needs a
    /// transcript (default: transcription.model).
    #[arg(long, value_name = "MODEL", requires = "ai")]
    pub transcribe_model: Option<String>,

    /// With --ai: ask the model again instead of reusing its saved answers.
    #[arg(long, requires = "ai")]
    pub reanalyze: bool,
}

#[derive(Debug, Args)]
pub struct TranscribeArgs {
    /// Clip directories (recordings/.../clips/03), or recording directories
    /// (all their clips).
    #[arg(required = true, num_args = 1..)]
    pub paths: Vec<PathBuf>,

    /// OpenAI model: `whisper-1` (timestamps: subtitles and sentence-aligned
    /// cuts) or `gpt-transcribe`, `gpt-4o-transcribe`, `gpt-4o-mini-transcribe`
    /// (text only). Default: transcription.model (whisper-1).
    #[arg(short, long, value_name = "MODEL")]
    pub model: Option<String>,

    /// Spoken language as an ISO-639-1 code, e.g. `en` (default: detect).
    #[arg(long, value_name = "CODE")]
    pub language: Option<String>,

    /// Keep the cuts as they are (do not move them to sentence boundaries).
    #[arg(long)]
    pub no_snap: bool,

    /// Transcribe whole recordings (in chunks, resumable) into
    /// <recording>/transcript.json instead of their clips. `clips --ai` uses
    /// it to find moments; clips made afterwards get their subtitles from it.
    #[arg(long)]
    pub full: bool,

    /// With --full: chunks sent at the same time (1-8, default 3).
    #[arg(long, value_name = "N")]
    pub concurrency: Option<usize>,

    /// Transcribe again (clips that already have a transcript; with --full,
    /// start the whole stream over).
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct ReviewArgs {
    /// Recording directory (recordings/<channel>/<timestamp>).
    pub dir: PathBuf,

    /// Local port (default: any free port).
    #[arg(long, value_name = "PORT")]
    pub port: Option<u16>,

    /// Only print the address instead of opening a browser.
    #[arg(long)]
    pub no_browser: bool,
}

#[derive(Debug, Args)]
pub struct RenderArgs {
    /// Clip directories, or recording directories (their clips, except the
    /// ones you discarded; with --approved only the ones you kept).
    #[arg(required = true, num_args = 1..)]
    pub paths: Vec<PathBuf>,

    /// `short` (9:16 -> short.mp4), `wide` (16:9 -> wide.mp4) or `both`
    /// (default: render.format, short).
    #[arg(long, value_name = "FORMAT")]
    pub format: Option<String>,

    /// 9:16 layout: `blur`, `crop` or `split` (facecam on top of the gameplay).
    #[arg(long, value_name = "LAYOUT")]
    pub layout: Option<String>,

    /// Facecam region for `split`: x,y,w,h as fractions of the frame, e.g.
    /// `0.75,0,0.25,0.33` (top-right corner).
    #[arg(long, value_name = "X,Y,W,H")]
    pub facecam: Option<String>,

    /// Gameplay region for `split` (default: the middle 80 %, full height).
    #[arg(long, value_name = "X,Y,W,H")]
    pub gameplay: Option<String>,

    /// Do not burn in captions.
    #[arg(long)]
    pub no_captions: bool,

    /// Only the clips marked keep on the review page.
    #[arg(long)]
    pub approved: bool,

    /// Render again even if the file is newer than the clip.
    #[arg(long)]
    pub force: bool,

    /// libx264 preset, e.g. `veryfast` (quicker, bigger) or `slow`.
    #[arg(long, value_name = "PRESET")]
    pub preset: Option<String>,

    /// libx264 quality 0-51 (lower is better; default 20).
    #[arg(long, value_name = "N")]
    pub crf: Option<u8>,
}

#[derive(Debug, Args)]
pub struct PublishArgs {
    /// Clip directories (recordings/.../clips/03) and/or recording
    /// directories (the whole recording).
    #[arg(required = true, num_args = 1..)]
    pub paths: Vec<PathBuf>,

    /// Video title; may use {channel}, {title}, {category}, {date}, {time},
    /// and for clips {clip}, {headline}, {summary}.
    #[arg(long, value_name = "TEXT")]
    pub title: Option<String>,

    /// Video description (same placeholders as --title).
    #[arg(long, value_name = "TEXT")]
    pub description: Option<String>,

    /// `private`, `unlisted` or `public` (default: youtube.privacy, private).
    #[arg(long, value_name = "PRIVACY")]
    pub privacy: Option<String>,

    /// Comma separated tags, e.g. `kick,xqc,just chatting`.
    #[arg(long, value_name = "TAGS", value_delimiter = ',')]
    pub tags: Option<Vec<String>>,

    /// Numeric YouTube category id (20 = Gaming, 24 = Entertainment).
    #[arg(long, value_name = "ID")]
    pub category: Option<String>,

    /// Schedule the release, e.g. `2026-11-22T18:00:00+01:00` (RFC 3339).
    /// The video stays private until then.
    #[arg(long, value_name = "TIME")]
    pub publish_at: Option<String>,

    /// Also publish a recording that is interrupted or has missing segments.
    #[arg(long)]
    pub allow_incomplete: bool,

    /// For recording directories: publish the clips you kept on the review
    /// page instead of the whole recording.
    #[arg(long)]
    pub approved: bool,

    /// Which file of a clip: `auto` (short.mp4, else wide.mp4, else
    /// clip.ts; renders older than the clip are skipped), `short`, `wide`
    /// or `raw` (clip.ts).
    #[arg(long, value_name = "FILE", default_value = "auto")]
    pub file: String,

    /// Upload again even if this recording was already published.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Subcommand)]
pub enum YoutubeCommand {
    /// Sign in with your Google account (opens a browser).
    Login {
        /// Only print the sign-in link instead of opening a browser.
        #[arg(long)]
        no_browser: bool,

        /// Local port for the sign-in redirect (default: any free port).
        /// Use a fixed port to forward it over SSH from a headless machine.
        #[arg(long, value_name = "PORT")]
        port: Option<u16>,
    },
    /// Sign out: revoke the stored token at Google and delete it.
    Logout,
    /// Show whether uploading is set up.
    Status,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print the path of the configuration file in use.
    Path,
    /// Print the effective configuration (file values merged with defaults).
    Show,
    /// Write a configuration file with all defaults (refuses to overwrite).
    Init {
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
    },
}
