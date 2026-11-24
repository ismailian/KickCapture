//! The OpenAI API for KickCapture:
//!
//! - speech-to-text (`POST /v1/audio/transcriptions`), see [`OpenAiClient::transcribe`];
//! - structured JSON answers from a language model (`POST /v1/responses`
//!   with a strict JSON schema), see [`responses`].
//!
//! For transcription the model is a parameter, so Whisper and the GPT transcription models are
//! interchangeable. What comes back differs:
//!
//! | model                                    | text | phrase + word timestamps |
//! |------------------------------------------|------|--------------------------|
//! | `whisper-1`                              | yes  | yes (`verbose_json`)     |
//! | `gpt-transcribe`, `gpt-4o(-mini)-transcribe` | yes  | no (`json` only)     |
//!
//! The API key never reaches a log line, an error or a `Debug` output.

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations, rust_2018_idioms)]

pub mod responses;
pub mod wav;

use std::{fmt, time::Duration};

use reqwest::{
    StatusCode,
    header::RETRY_AFTER,
    multipart::{Form, Part},
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use url::Url;

/// The API refuses larger uploads.
pub const MAX_UPLOAD_BYTES: usize = 25 * 1024 * 1024;
pub const DEFAULT_API_BASE: &str = "https://api.openai.com/v1/";
/// Whisper ignores prompts beyond 224 tokens; keep it short.
const MAX_PROMPT_CHARS: usize = 400;
const MAX_ATTEMPTS: u32 = 5;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no OpenAI API key: set OPENAI_API_KEY (or openai.api_key in the config file)")]
    NoApiKey,

    #[error("OpenAI rejected the API key (HTTP {0}); check OPENAI_API_KEY")]
    Unauthorized(u16),

    #[error("OpenAI API error {status}: {message}")]
    Api { status: u16, message: String },

    #[error("network error talking to OpenAI: {0}")]
    Network(String),

    #[error("unexpected response from OpenAI: {0}")]
    Protocol(String),

    #[error("invalid request: {0}")]
    Invalid(String),

    #[error("the model declined to answer: {0}")]
    Refused(String),

    #[error("the model's answer was cut off ({0}); try a smaller section or a larger output limit")]
    Incomplete(String),

    #[error("operation cancelled")]
    Cancelled,
}

impl Error {
    fn is_transient(&self) -> bool {
        match self {
            Self::Network(_) => true,
            Self::Api { status, .. } => matches!(status, 408 | 409 | 429 | 500..=599),
            _ => false,
        }
    }
}

/// What timing a transcription model returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timing {
    /// Phrases and words (`whisper-1`, `verbose_json`).
    Words,
    /// Phrases only (`gpt-4o-transcribe-diarize`, `diarized_json`).
    Segments,
    /// Text only (`gpt-transcribe`, `gpt-4o(-mini)-transcribe`).
    None,
}

pub fn timing(model: &str) -> Timing {
    if model.starts_with("whisper") {
        Timing::Words
    } else if model.contains("diarize") {
        Timing::Segments
    } else {
        Timing::None
    }
}

/// Whether a model returns any timestamps itself.
pub fn model_has_timestamps(model: &str) -> bool {
    timing(model) != Timing::None
}

#[derive(Clone)]
pub struct OpenAiClient {
    http: reqwest::Client,
    api_base: Url,
    api_key: String,
}

impl fmt::Debug for OpenAiClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiClient").field("api_base", &self.api_base.as_str()).field("api_key", &"<redacted>").finish()
    }
}

/// One transcription request.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    pub model: &'a str,
    /// Audio in a supported container (KickCapture sends WAV).
    pub audio: Vec<u8>,
    pub file_name: &'a str,
    pub content_type: &'a str,
    /// ISO-639-1, or `None` to detect.
    pub language: Option<&'a str>,
    /// Context that helps with names and spelling (channel, stream title).
    pub prompt: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    /// Seconds from the start of the uploaded audio.
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_speech_prob: Option<f64>,
    /// Mean token log probability (very low: probably misheard).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_logprob: Option<f64>,
    /// gzip compression ratio of the text (high: repeated, looping text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression_ratio: Option<f64>,
}

impl Segment {
    /// Whisper's own signs of a hallucination: silence or music it "heard"
    /// as speech (very likely no speech *and* low confidence), or looping
    /// text. Kept conservative: stream audio (music, game sounds) raises
    /// `no_speech_prob` on real speech too.
    pub fn is_probably_hallucinated(&self) -> bool {
        let no_speech = self.no_speech_prob.unwrap_or(0.0);
        let logprob = self.avg_logprob.unwrap_or(0.0);
        (no_speech > 0.8 && logprob < -0.7) || self.compression_ratio.is_some_and(|c| c > 2.6) || logprob < -2.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub word: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transcription {
    pub model: String,
    pub text: String,
    pub language: Option<String>,
    /// Empty for models without timestamps.
    pub segments: Vec<Segment>,
    pub words: Vec<Word>,
    /// The model returned timing (segments may still be empty: no speech).
    #[serde(default)]
    pub timed: bool,
}

impl Transcription {
    pub fn has_timestamps(&self) -> bool {
        !self.segments.is_empty()
    }
}

impl OpenAiClient {
    /// `api_base` must be HTTPS (plain HTTP only for a local test server).
    pub fn new(api_key: String, api_base: &str, connect_timeout: Duration) -> Result<Self> {
        if api_key.trim().is_empty() {
            return Err(Error::NoApiKey);
        }
        let mut api_base = Url::parse(api_base).map_err(|_| Error::Invalid("invalid API base URL".into()))?;
        if !api_base.path().ends_with('/') {
            api_base.set_path(&format!("{}/", api_base.path()));
        }
        let loopback = api_base.scheme() == "http" && matches!(api_base.host_str(), Some("127.0.0.1" | "localhost"));
        if api_base.scheme() != "https" && !loopback {
            return Err(Error::Invalid("the API base URL must be https".into()));
        }
        let http = reqwest::Client::builder()
            .user_agent(concat!("kickcapture/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(connect_timeout)
            // The key must not follow a redirect to another host.
            .redirect(reqwest::redirect::Policy::none())
            .https_only(!loopback)
            .build()
            .map_err(|e| Error::Invalid(format!("HTTP client: {}", e.without_url())))?;
        Ok(Self { http, api_base, api_key: api_key.trim().to_owned() })
    }

    /// Transcribes `req.audio`, retrying rate limits and server errors.
    pub async fn transcribe(&self, req: &Request<'_>, cancel: &CancellationToken) -> Result<Transcription> {
        if req.model.trim().is_empty() {
            return Err(Error::Invalid("no model given".into()));
        }
        if req.audio.len() > MAX_UPLOAD_BYTES {
            return Err(Error::Invalid(format!(
                "audio is {} MB; the API accepts at most 25 MB",
                req.audio.len() / (1024 * 1024)
            )));
        }
        self.with_retries("transcription", cancel, || self.attempt(req)).await
    }

    /// Runs `attempt` until it succeeds, fails permanently, or is cancelled;
    /// rate limits and server errors are retried with backoff.
    pub(crate) async fn with_retries<T, F, Fut>(&self, what: &str, cancel: &CancellationToken, attempt: F) -> Result<T>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<T, (Error, Option<Duration>)>>,
    {
        let mut n = 0;
        loop {
            n += 1;
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(Error::Cancelled),
                r = attempt() => r,
            };
            match result {
                Ok(t) => return Ok(t),
                Err((e, retry_after)) if e.is_transient() && n < MAX_ATTEMPTS => {
                    let backoff = Duration::from_millis(1000 * (1 << (n - 1)))
                        .mul_f64(0.8 + fastrand::f64() * 0.4)
                        .max(retry_after.unwrap_or_default())
                        .min(Duration::from_secs(60));
                    tracing::warn!(error = %e, attempt = n, wait_ms = backoff.as_millis() as u64, "{what} failed; retrying");
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(Error::Cancelled),
                        () = tokio::time::sleep(backoff) => {}
                    }
                }
                Err((e, _)) => return Err(e),
            }
        }
    }

    /// Sends a prepared request; returns the status, `Retry-After` and body.
    pub(crate) async fn send(
        &self,
        req: reqwest::RequestBuilder,
    ) -> std::result::Result<(StatusCode, bytes::Bytes), (Error, Option<Duration>)> {
        let resp = req.bearer_auth(&self.api_key).send().await.map_err(|e| (network(&e), None))?;
        let status = resp.status();
        let retry_after = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let body = resp.bytes().await.map_err(|e| (network(&e), None))?;
        if !status.is_success() {
            return Err((api_error(status, &body), retry_after));
        }
        Ok((status, body))
    }

    pub(crate) fn endpoint(&self, path: &str) -> Url {
        self.api_base.join(path).expect("static path")
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    async fn attempt(&self, req: &Request<'_>) -> std::result::Result<Transcription, (Error, Option<Duration>)> {
        let kind = timing(req.model);
        let file = Part::bytes(req.audio.clone())
            .file_name(req.file_name.to_owned())
            .mime_str(req.content_type)
            .map_err(|_| (Error::Invalid("invalid content type".into()), None))?;
        let mut form = Form::new().text("model", req.model.to_owned()).part("file", file).text("temperature", "0");
        form = match kind {
            Timing::Words => form
                .text("response_format", "verbose_json")
                .text("timestamp_granularities[]", "segment")
                .text("timestamp_granularities[]", "word"),
            Timing::Segments => form.text("response_format", "diarized_json").text("chunking_strategy", "auto"),
            Timing::None => form.text("response_format", "json"),
        };
        if let Some(l) = req.language {
            form = form.text("language", l.to_owned());
        }
        // The diarizing model takes no prompt.
        if let Some(p) = req.prompt.filter(|p| !p.trim().is_empty() && kind != Timing::Segments) {
            form = form.text("prompt", p.chars().take(MAX_PROMPT_CHARS).collect::<String>());
        }
        // Generous: the server transcribes before it answers.
        let timeout = Duration::from_secs(120 + req.audio.len() as u64 / (64 * 1024));
        let (_, body) = self.send(self.http.post(self.endpoint("audio/transcriptions")).multipart(form).timeout(timeout)).await?;
        let prompt = req.prompt.filter(|_| kind != Timing::Segments);
        parse(req.model, kind != Timing::None, &body).map(|t| drop_prompt_echo(t, prompt)).map_err(|e| (e, None))
    }
}

fn network(e: &reqwest::Error) -> Error {
    Error::Network(
        if e.is_timeout() {
            "timeout"
        } else if e.is_connect() {
            "connection failed"
        } else {
            "connection interrupted"
        }
        .into(),
    )
}

fn api_error(status: StatusCode, body: &[u8]) -> Error {
    #[derive(Deserialize)]
    struct Body {
        error: Inner,
    }
    #[derive(Deserialize)]
    struct Inner {
        message: Option<String>,
    }
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Error::Unauthorized(status.as_u16());
    }
    let message = serde_json::from_slice::<Body>(body)
        .ok()
        .and_then(|b| b.error.message)
        .unwrap_or_else(|| "request failed".into());
    Error::Api { status: status.as_u16(), message: message.chars().filter(|c| !c.is_control()).take(300).collect() }
}

/// Lower-case words, letters and digits only.
fn words_of(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// Whether `text` is the prompt coming back rather than speech: on music,
/// noise or silence Whisper (and the GPT transcribers) often "transcribe"
/// their prompt, sometimes with a word or number changed.
fn echoes_prompt(text: &str, prompt: &str) -> bool {
    let said = words_of(text);
    if said.is_empty() {
        return false;
    }
    let known: std::collections::HashSet<String> = words_of(prompt).into_iter().collect();
    let shared = said.iter().filter(|w| known.contains(*w)).count();
    // Every word of a short phrase, or nearly every word of a longer one.
    if said.len() < 3 { shared == said.len() } else { shared as f64 / said.len() as f64 >= 0.8 }
}

/// Removes the parts of a transcription that only repeat the prompt.
fn drop_prompt_echo(mut t: Transcription, prompt: Option<&str>) -> Transcription {
    let Some(prompt) = prompt.filter(|p| !p.trim().is_empty()) else { return t };
    if t.segments.is_empty() {
        if echoes_prompt(&t.text, prompt) {
            tracing::debug!("transcription repeated the prompt; dropped");
            t.text.clear();
            t.words.clear();
        }
        return t;
    }
    let (echo, kept): (Vec<Segment>, Vec<Segment>) = t.segments.into_iter().partition(|s| echoes_prompt(&s.text, prompt));
    if !echo.is_empty() {
        tracing::debug!(dropped = echo.len(), "transcription segments repeated the prompt; dropped");
        t.words.retain(|w| !echo.iter().any(|s| w.start >= s.start - 0.05 && w.end <= s.end + 0.05));
        t.text = kept.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ");
    }
    t.segments = kept;
    t
}

fn parse(model: &str, timestamps: bool, body: &[u8]) -> Result<Transcription> {
    #[derive(Deserialize)]
    struct Raw {
        text: String,
        language: Option<String>,
        #[serde(default)]
        segments: Vec<Segment>,
        #[serde(default)]
        words: Vec<Word>,
    }
    let raw: Raw = serde_json::from_slice(body).map_err(|_| Error::Protocol("unreadable transcription".into()))?;
    let finite = |a: f64, b: f64| a.is_finite() && b.is_finite() && a >= 0.0 && b >= a;
    let mut segments: Vec<Segment> = raw.segments.into_iter().filter(|s| finite(s.start, s.end)).collect();
    let mut words: Vec<Word> = raw.words.into_iter().filter(|w| finite(w.start, w.end)).collect();
    if !timestamps {
        segments.clear();
        words.clear();
    }
    for s in &mut segments {
        s.text = s.text.trim().to_owned();
    }
    for w in &mut words {
        w.word = w.word.trim().to_owned();
    }
    segments.retain(|s| !s.text.is_empty());
    Ok(Transcription { model: model.to_owned(), text: raw.text.trim().to_owned(), language: raw.language, segments, words, timed: timestamps })
}

#[cfg(test)]
mod echo_tests {
    use super::*;

    fn seg(start: f64, end: f64, text: &str) -> Segment {
        Segment { start, end, text: text.into(), no_speech_prob: None, avg_logprob: None, compression_ratio: None }
    }

    #[test]
    fn prompt_echo_is_dropped_speech_is_kept() {
        let prompt = "Livestream by n3on: N3on x Nevaeh Hawaii Day 1";
        assert!(echoes_prompt("N3on x Nevaeh Hawaii Day 2", prompt));
        assert!(echoes_prompt("n3on", "n3on"));
        assert!(!echoes_prompt("bro look at that car over there", prompt));
        assert!(!echoes_prompt("Day one in Hawaii was crazy, chat", prompt));
        let t = Transcription {
            model: "whisper-1".into(),
            text: "N3on x Nevaeh Hawaii Day 2 no way bro".into(),
            language: None,
            segments: vec![seg(11.1, 29.3, "N3on x Nevaeh Hawaii Day 2"), seg(30.0, 31.5, "no way bro")],
            words: vec![
                Word { start: 11.1, end: 12.5, word: "N3on".into() },
                Word { start: 30.0, end: 30.4, word: "no".into() },
            ],
            timed: true,
        };
        let t = drop_prompt_echo(t, Some(prompt));
        assert_eq!(t.segments.len(), 1);
        assert_eq!(t.text, "no way bro");
        assert_eq!(t.words.len(), 1);
        // Text-only answers: the whole text.
        let only = Transcription { model: "gpt-transcribe".into(), text: "N3on x Nevaeh Hawaii Day 1".into(), language: None, segments: vec![], words: vec![], timed: false };
        assert!(drop_prompt_echo(only, Some(prompt)).text.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whisper_verbose_json_parses() {
        let body = br#"{"task":"transcribe","language":"english","duration":4.2,"text":" No way. That's insane! ",
            "segments":[{"id":0,"seek":0,"start":0.0,"end":1.2,"text":" No way.","tokens":[1],"temperature":0.0,
                         "avg_logprob":-0.2,"compression_ratio":1.1,"no_speech_prob":0.01},
                        {"id":1,"seek":0,"start":1.2,"end":3.9,"text":" That's insane!","tokens":[2],"temperature":0.0,
                         "avg_logprob":-0.2,"compression_ratio":1.1,"no_speech_prob":0.02},
                        {"id":2,"seek":0,"start":3.0,"end":"bad","text":"x"}],
            "words":[{"word":"No","start":0.0,"end":0.4},{"word":"way","start":0.4,"end":1.1},{"word":"x","start":-1,"end":0}]}"#;
        // A malformed segment fails the whole parse: the API never sends one.
        assert!(parse("whisper-1", true, body).is_err());
        let ok = String::from_utf8_lossy(body).replace(r#",
                        {"id":2,"seek":0,"start":3.0,"end":"bad","text":"x"}"#, "");
        let t = parse("whisper-1", true, ok.as_bytes()).unwrap();
        assert_eq!(t.text, "No way. That's insane!");
        assert_eq!(t.segments.len(), 2);
        assert_eq!(t.segments[1].text, "That's insane!");
        assert_eq!(t.words.len(), 2, "negative times are dropped");
        assert!(t.has_timestamps());
    }

    #[test]
    fn diarized_json_gives_segments_and_timing_kinds() {
        let body = br#"{"task":"transcribe","duration":6.0,"text":"No way. Really.","segments":[
            {"type":"transcript.text.segment","id":"seg_0","start":0.2,"end":2.0,"text":" No way.","speaker":"A"},
            {"type":"transcript.text.segment","id":"seg_1","start":2.5,"end":4.1,"text":"Really.","speaker":"B"}]}"#;
        let t = parse("gpt-4o-transcribe-diarize", true, body).unwrap();
        assert!(t.timed && t.has_timestamps());
        assert_eq!(t.segments.len(), 2);
        assert_eq!((t.segments[1].start, t.segments[1].text.as_str()), (2.5, "Really."));
        assert!(t.words.is_empty());
        assert_eq!(timing("whisper-1"), Timing::Words);
        assert_eq!(timing("gpt-4o-transcribe-diarize"), Timing::Segments);
        assert_eq!(timing("gpt-transcribe"), Timing::None);
        // Real speech over music keeps its segment; silence and loops go.
        let seg = |ns: f64, lp: f64, cr: f64| Segment { start: 0.0, end: 1.0, text: "x".into(), no_speech_prob: Some(ns), avg_logprob: Some(lp), compression_ratio: Some(cr) };
        assert!(!seg(0.7, -0.4, 1.3).is_probably_hallucinated());
        assert!(seg(0.95, -1.1, 1.3).is_probably_hallucinated());
        assert!(seg(0.1, -0.3, 3.0).is_probably_hallucinated());
    }

    #[test]
    fn gpt_json_has_text_only() {
        let t = parse("gpt-transcribe", false, br#"{"text":"No way.","usage":{"type":"tokens","input_tokens":5}}"#).unwrap();
        assert_eq!(t.text, "No way.");
        assert!(!t.has_timestamps());
        assert!(model_has_timestamps("whisper-1") && !model_has_timestamps("gpt-4o-transcribe"));
    }

    #[test]
    fn errors_are_classified_without_secrets() {
        assert!(matches!(api_error(StatusCode::UNAUTHORIZED, b"{}"), Error::Unauthorized(401)));
        let e = api_error(StatusCode::BAD_REQUEST, br#"{"error":{"message":"response_format 'verbose_json' is not compatible"}}"#);
        assert!(e.to_string().contains("not compatible"));
        assert!(!e.is_transient());
        assert!(api_error(StatusCode::TOO_MANY_REQUESTS, b"").is_transient());
        let c = OpenAiClient::new("sk-secret-123".into(), DEFAULT_API_BASE, Duration::from_secs(5)).unwrap();
        assert!(!format!("{c:?}").contains("secret"));
        assert!(OpenAiClient::new("k".into(), "http://api.example.com/v1/", Duration::from_secs(5)).is_err());
        assert!(matches!(OpenAiClient::new("  ".into(), DEFAULT_API_BASE, Duration::from_secs(5)), Err(Error::NoApiKey)));
    }
}
