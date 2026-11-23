//! Kick chat capture, recorded next to the video as `chat.ndjson`.
//!
//! Uses the same anonymous path as a logged-out viewer on kick.com:
//!
//! 1. `GET  kick.com/api/v2/channels/<slug>`: channel and chatroom ids
//! 2. `POST web.kick.com/api/v1/realtime/channels/<id>/chat/connection`:
//!    which realtime server to use (Centrifugo)
//! 3. `POST web.kick.com/api/v1/realtime/auth/connection`: a guest token
//! 4. websocket: `connect`, then `subscribe` to `chatrooms.<chatroom>.v2`;
//!    every `App\Events\ChatMessageEvent` publication is one message.
//!
//! Chat is best effort: a failure here never affects the video recording.
//! Disconnects are written to the file as status lines, so analysis can tell
//! "quiet chat" from "no data".

use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use chrono::{DateTime, SecondsFormat, Utc};
use futures::{SinkExt, StreamExt};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue, ORIGIN};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{Error, Result, http::HttpClient, monitor::Metrics};

pub const CHAT_FILE: &str = "chat.ndjson";
const MESSAGE_EVENT: &str = "App\\Events\\ChatMessageEvent";
/// Silence (not even a server ping) after which the connection is renewed.
const IDLE_TIMEOUT: Duration = Duration::from_secs(70);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Remembered message ids, to drop duplicates across reconnects.
const DEDUP_WINDOW: usize = 4096;

/// Where to reach Kick. Overridable for tests.
#[derive(Debug, Clone)]
pub struct ChatEndpoints {
    /// Base for `api/v2/channels/<slug>` (`https://kick.com/`).
    pub channel_api: Url,
    /// Base for `v1/realtime/...` (`https://web.kick.com/api/`).
    pub realtime_api: Url,
    /// Value of the `Origin` header.
    pub origin: String,
}

impl Default for ChatEndpoints {
    fn default() -> Self {
        Self {
            channel_api: Url::parse(super::KICK_API_BASE).expect("static URL"),
            realtime_api: Url::parse("https://web.kick.com/api/").expect("static URL"),
            origin: "https://kick.com".into(),
        }
    }
}

impl ChatEndpoints {
    fn is_loopback_test(&self) -> bool {
        self.realtime_api.scheme() == "http" && matches!(self.realtime_api.host_str(), Some("127.0.0.1" | "localhost"))
    }

    /// The realtime server must be Kick's (or the local test server).
    fn check_socket_url(&self, url: &Url) -> Result<()> {
        let host = url.host_str().unwrap_or_default();
        let ok = match url.scheme() {
            "wss" => host == "kick.com" || host.ends_with(".kick.com"),
            "ws" => self.is_loopback_test() && matches!(host, "127.0.0.1" | "localhost"),
            _ => false,
        };
        if ok { Ok(()) } else { Err(Error::Unsupported(format!("unexpected chat server `{host}`"))) }
    }
}

/// A channel's chat and where to reach it.
#[derive(Debug, Clone)]
pub struct ChatSource {
    pub channel: String,
    pub endpoints: ChatEndpoints,
}

/// One line of `chat.ndjson`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ChatLine {
    /// A chat message. `at` is Kick's server time (second precision),
    /// `recv` the local receive time (millisecond precision).
    Msg { at: DateTime<Utc>, recv: DateTime<Utc>, id: String, user: String, text: String },
    /// Connection state changes; chat between `connected: false` and the
    /// next `connected: true` was not captured.
    Status {
        recv: DateTime<Utc>,
        connected: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, Copy)]
struct ChatIds {
    channel_id: u64,
    chatroom_id: u64,
}

/// Records the chat of `channel` into `out` until `cancel` fires.
pub async fn capture_chat(
    http: HttpClient,
    source: ChatSource,
    out: PathBuf,
    metrics: Arc<Metrics>,
    cancel: CancellationToken,
) {
    let writer = match ChatWriter::open(out).await {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(error = %e, "chat capture disabled");
            return;
        }
    };
    run_chat(http, source, Sink::File(writer), metrics, cancel).await;
}

/// Follows the chat of `channel` live: every line (messages and connection
/// changes) goes to `tx`, until `cancel` fires or the receiver is dropped.
/// Same connection, reconnects and de-duplication as [`capture_chat`].
pub async fn follow_chat(
    http: HttpClient,
    source: ChatSource,
    tx: tokio::sync::mpsc::UnboundedSender<ChatLine>,
    cancel: CancellationToken,
) {
    let stop = cancel.child_token();
    let watch_rx = {
        let (tx2, stop2) = (tx.clone(), stop.clone());
        tokio::spawn(async move {
            tx2.closed().await;
            stop2.cancel();
        })
    };
    run_chat(http, source, Sink::Channel(tx), Arc::new(Metrics::new()), stop).await;
    watch_rx.abort();
}

/// Where chat lines go.
enum Sink {
    File(ChatWriter),
    Channel(tokio::sync::mpsc::UnboundedSender<ChatLine>),
}

impl Sink {
    async fn write(&mut self, line: &ChatLine) -> Result<()> {
        match self {
            Self::File(w) => w.write(line).await,
            Self::Channel(tx) => tx.send(line.clone()).map_err(|_| Error::Cancelled),
        }
    }

    async fn finish(self) -> Result<()> {
        match self {
            Self::File(w) => w.finish().await,
            Self::Channel(_) => Ok(()),
        }
    }
}

async fn run_chat(http: HttpClient, source: ChatSource, mut writer: Sink, metrics: Arc<Metrics>, cancel: CancellationToken) {
    let client = Client { http, endpoints: source.endpoints, channel: source.channel };
    let mut ids: Option<ChatIds> = None;
    let mut seen = Dedup::default();
    let mut backoff = Duration::from_secs(1);
    let mut was_connected = false;
    while !cancel.is_cancelled() {
        let attempt = async {
            let ids = match ids {
                Some(i) => i,
                None => *ids.insert(client.ids().await?),
            };
            client.run(ids, &mut writer, &mut seen, &metrics, &mut was_connected, &cancel).await
        };
        let result = tokio::select! {
            () = cancel.cancelled() => break,
            r = attempt => r,
        };
        if cancel.is_cancelled() {
            break;
        }
        let reason = match result {
            // A planned renewal (token expiry): reconnect right away.
            Ok(()) => {
                backoff = Duration::from_secs(1);
                continue;
            }
            Err(e) => e.to_string(),
        };
        if was_connected {
            was_connected = false;
            let _ = writer.write(&ChatLine::Status { recv: Utc::now(), connected: false, reason: Some(reason.clone()) }).await;
        }
        tracing::debug!(error = %reason, retry_in_s = backoff.as_secs(), "chat connection lost");
        tokio::select! {
            () = cancel.cancelled() => break,
            () = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
    if was_connected {
        let _ = writer.write(&ChatLine::Status { recv: Utc::now(), connected: false, reason: Some("recording stopped".into()) }).await;
    }
    let _ = writer.finish().await;
}

struct Client {
    http: HttpClient,
    endpoints: ChatEndpoints,
    channel: String,
}

impl Client {
    async fn ids(&self) -> Result<ChatIds> {
        #[derive(Deserialize)]
        struct Channel {
            id: u64,
            chatroom: Option<Chatroom>,
        }
        #[derive(Deserialize)]
        struct Chatroom {
            id: u64,
        }
        let url = self
            .endpoints
            .channel_api
            .join(&format!("api/v2/channels/{}", self.channel))
            .map_err(|e| Error::ResolutionFailed(e.to_string()))?;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let body = self.http.fetch(&url, &headers).await?.body;
        let ch: Channel =
            serde_json::from_slice(&body).map_err(|_| Error::ResolutionFailed("unexpected Kick channel response".into()))?;
        let chatroom = ch.chatroom.ok_or_else(|| Error::ResolutionFailed("channel has no chatroom".into()))?;
        Ok(ChatIds { channel_id: ch.id, chatroom_id: chatroom.id })
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        let url = self.endpoints.realtime_api.join(path).map_err(|e| Error::ResolutionFailed(e.to_string()))?;
        let resp = self
            .http
            .inner()
            .post(url.clone())
            .header(ACCEPT, "application/json")
            .header(CONTENT_TYPE, "application/json")
            .header(ORIGIN, &self.endpoints.origin)
            .json(&body)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| Error::from_reqwest(e, &url))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(Error::HttpStatus { status: status.as_u16(), url: (&url).into(), retry_after: None });
        }
        let bytes = resp.bytes().await.map_err(|e| Error::from_reqwest(e, &url))?;
        if bytes.len() > 64 * 1024 {
            return Err(Error::TooLarge { url: (&url).into(), limit: 64 * 1024 });
        }
        serde_json::from_slice(&bytes).map_err(|_| Error::ResolutionFailed("unexpected Kick realtime response".into()))
    }

    /// One connection: returns `Ok` when it should be renewed (token about to
    /// expire), `Err` when it failed.
    async fn run(
        &self,
        ids: ChatIds,
        writer: &mut Sink,
        seen: &mut Dedup,
        metrics: &Metrics,
        was_connected: &mut bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let client_id = format!("kc-{:016x}", fastrand::u64(..));
        let caps = json!({
            "client": {"id": client_id, "type": "web"},
            "capabilities": {"accepted_providers": [{"provider": "centrifugo"}]},
        });
        let conn = self.post(&format!("v1/realtime/channels/{}/chat/connection", ids.channel_id), caps).await?;
        let socket = conn["data"]["connections"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["provider"] == "centrifugo")
            .and_then(|c| c["credentials"]["url"].as_str())
            .ok_or_else(|| Error::Unsupported("Kick offered no supported chat transport".into()))?;
        let socket = Url::parse(socket).map_err(|_| Error::Unsupported("invalid chat server URL".into()))?;
        self.endpoints.check_socket_url(&socket)?;
        let token = self.post("v1/realtime/auth/connection", json!({"client_id": client_id})).await?;
        let token = token["data"]["token"]
            .as_str()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::ResolutionFailed("no chat token".into()))?
            .to_owned();
        let channel = format!("chatrooms.{}.v2", ids.chatroom_id);
        let channel_token = self
            .post("v1/realtime/auth/channel", json!({"channel": channel}))
            .await
            .ok()
            .and_then(|v| v["data"]["token"].as_str().map(str::to_owned))
            .unwrap_or_default();

        let mut request = socket.as_str().into_client_request().map_err(|e| Error::Unsupported(e.to_string()))?;
        if let Ok(origin) = HeaderValue::from_str(&self.endpoints.origin) {
            request.headers_mut().insert(ORIGIN, origin);
        }
        let net = |e: tokio_tungstenite::tungstenite::Error| Error::Network {
            url: (&socket).into(),
            kind: match e {
                tokio_tungstenite::tungstenite::Error::Http(r) => format!("HTTP {}", r.status()),
                _ => "websocket failure".into(),
            },
        };
        let (mut ws, _) = tokio::time::timeout(Duration::from_secs(20), tokio_tungstenite::connect_async(request))
            .await
            .map_err(|_| Error::Network { url: (&socket).into(), kind: "timeout".into() })?
            .map_err(net)?;
        ws.send(Message::text(json!({"id": 1, "connect": {"token": token, "name": "js"}}).to_string()))
            .await
            .map_err(net)?;
        let mut subscribe = json!({"id": 2, "subscribe": {"channel": channel}});
        if !channel_token.is_empty() {
            subscribe["subscribe"]["token"] = json!(channel_token);
        }
        ws.send(Message::text(subscribe.to_string())).await.map_err(net)?;

        let mut renew_at: Option<tokio::time::Instant> = None;
        loop {
            let renew = async {
                match renew_at {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            };
            let frame = tokio::select! {
                () = cancel.cancelled() => return Ok(()),
                () = renew => return Ok(()),
                f = tokio::time::timeout(IDLE_TIMEOUT, ws.next()) => f,
            };
            let msg = match frame {
                Err(_) => return Err(Error::Network { url: (&socket).into(), kind: "chat went silent".into() }),
                Ok(None) => return Err(Error::Network { url: (&socket).into(), kind: "closed by server".into() }),
                Ok(Some(m)) => m.map_err(net)?,
            };
            let text = match msg {
                Message::Text(t) => t.to_string(),
                Message::Ping(p) => {
                    ws.send(Message::Pong(p)).await.map_err(net)?;
                    continue;
                }
                Message::Close(_) => return Err(Error::Network { url: (&socket).into(), kind: "closed by server".into() }),
                _ => continue,
            };
            // Centrifugo may batch several JSON replies per frame.
            for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
                match classify(&v) {
                    Frame::Ping => ws.send(Message::text("{}")).await.map_err(net)?,
                    Frame::Connected { ttl } => {
                        if let Some(ttl) = ttl {
                            // Reconnect with a fresh token a minute before it expires.
                            let secs = ttl.saturating_sub(60).max(30);
                            renew_at = Some(tokio::time::Instant::now() + Duration::from_secs(secs));
                        }
                    }
                    Frame::Subscribed => {
                        if !*was_connected {
                            *was_connected = true;
                            writer.write(&ChatLine::Status { recv: Utc::now(), connected: true, reason: None }).await?;
                            tracing::info!(channel = %self.channel, "chat capture connected");
                        }
                    }
                    Frame::Error(e) => return Err(Error::ResolutionFailed(format!("chat server refused: {e}"))),
                    Frame::Message(m) => {
                        let ChatLine::Msg { id, .. } = &m else { continue };
                        if seen.insert(id) {
                            writer.write(&m).await?;
                            metrics.chat_messages.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Frame::Other => {}
                }
            }
        }
    }
}

enum Frame {
    Ping,
    Connected { ttl: Option<u64> },
    Subscribed,
    Error(String),
    Message(ChatLine),
    Other,
}

fn classify(v: &Value) -> Frame {
    if v.as_object().is_some_and(serde_json::Map::is_empty) {
        return Frame::Ping;
    }
    if let Some(err) = v.get("error") {
        let msg = err["message"].as_str().unwrap_or("error");
        return Frame::Error(msg.chars().take(120).collect());
    }
    if let Some(c) = v.get("connect") {
        return Frame::Connected { ttl: c["ttl"].as_u64() };
    }
    if v.get("subscribe").is_some() {
        return Frame::Subscribed;
    }
    let Some(data) = v.get("push").and_then(|p| p.get("pub")).and_then(|p| p.get("data")) else {
        return Frame::Other;
    };
    parse_publication(data).map_or(Frame::Other, Frame::Message)
}

/// `{"event": "App\\Events\\ChatMessageEvent", "data": "<json string>"}`.
fn parse_publication(data: &Value) -> Option<ChatLine> {
    if data["event"].as_str() != Some(MESSAGE_EVENT) {
        return None;
    }
    // The payload is a JSON document inside a string (Pusher heritage).
    let inner: Value = match &data["data"] {
        Value::String(s) => serde_json::from_str(s).ok()?,
        other => other.clone(),
    };
    let at = inner["created_at"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok())?.with_timezone(&Utc);
    let id = inner["id"].as_str()?.to_owned();
    let user = inner["sender"]["username"].as_str().unwrap_or_default();
    let text = inner["content"].as_str().unwrap_or_default();
    Some(ChatLine::Msg {
        at,
        recv: Utc::now(),
        id,
        // Bounded: one hostile message must not bloat the file.
        user: user.chars().take(64).collect(),
        text: text.chars().take(1000).collect(),
    })
}

#[derive(Default)]
struct Dedup {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl Dedup {
    /// `true` if `id` was not seen recently.
    fn insert(&mut self, id: &str) -> bool {
        if self.set.contains(id) {
            return false;
        }
        if self.order.len() == DEDUP_WINDOW
            && let Some(old) = self.order.pop_front()
        {
            self.set.remove(&old);
        }
        self.set.insert(id.to_owned());
        self.order.push_back(id.to_owned());
        true
    }
}

/// Appends lines to `chat.ndjson` (resumed recordings keep appending).
struct ChatWriter {
    file: tokio::fs::File,
    path: PathBuf,
    last_sync: tokio::time::Instant,
}

impl ChatWriter {
    async fn open(path: PathBuf) -> Result<Self> {
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
            .map_err(|e| Error::io(format!("opening {}", path.display()), e))?;
        Ok(Self { file, path, last_sync: tokio::time::Instant::now() })
    }

    async fn write(&mut self, line: &ChatLine) -> Result<()> {
        let mut bytes = serde_json::to_vec(line).map_err(|e| Error::Manifest(e.to_string()))?;
        bytes.push(b'\n');
        let ctx = || format!("writing {}", self.path.display());
        self.file.write_all(&bytes).await.map_err(|e| Error::io(ctx(), e))?;
        if self.last_sync.elapsed() > Duration::from_secs(10) {
            self.file.sync_data().await.map_err(|e| Error::io(ctx(), e))?;
            self.last_sync = tokio::time::Instant::now();
        }
        Ok(())
    }

    async fn finish(mut self) -> Result<()> {
        self.file.flush().await.map_err(|e| Error::io(format!("writing {}", self.path.display()), e))?;
        self.file.sync_all().await.map_err(|e| Error::io(format!("syncing {}", self.path.display()), e))
    }
}

/// Reads `chat.ndjson`, skipping damaged lines (e.g. a torn final line).
pub fn read_chat(path: &std::path::Path) -> Result<Vec<ChatLine>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io(format!("reading {}", path.display()), e)),
    };
    Ok(text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
}

/// Timestamp format used in the file.
pub fn format_time(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publication(id: &str, content: &str) -> Value {
        let inner = json!({
            "id": id, "chatroom_id": 1, "content": content, "type": "message",
            "created_at": "2026-11-20T11:29:53+00:00",
            "sender": {"id": 7, "username": "viewer1", "slug": "viewer1", "identity": {"color": "#fff", "badges": []}}
        });
        json!({"push": {"channel": "chatrooms.1.v2", "pub": {"data": {"event": MESSAGE_EVENT, "data": inner.to_string()}}}})
    }

    #[test]
    fn parses_chat_publications() {
        match classify(&publication("m1", "KEKW [emote:1:KEKW]")) {
            Frame::Message(ChatLine::Msg { id, user, text, at, .. }) => {
                assert_eq!(id, "m1");
                assert_eq!(user, "viewer1");
                assert_eq!(text, "KEKW [emote:1:KEKW]");
                assert_eq!(at.to_rfc3339(), "2026-11-20T11:29:53+00:00");
            }
            _ => panic!("not a message"),
        }
    }

    #[test]
    fn classifies_protocol_frames() {
        assert!(matches!(classify(&json!({})), Frame::Ping));
        assert!(matches!(classify(&json!({"id": 1, "connect": {"ttl": 2698}})), Frame::Connected { ttl: Some(2698) }));
        assert!(matches!(classify(&json!({"id": 2, "subscribe": {}})), Frame::Subscribed));
        assert!(matches!(classify(&json!({"id": 2, "error": {"code": 103, "message": "permission denied"}})), Frame::Error(_)));
        let other = json!({"push": {"pub": {"data": {"event": "App\\Events\\PollUpdateEvent", "data": "{}"}}}});
        assert!(matches!(classify(&other), Frame::Other));
    }

    #[test]
    fn dedup_forgets_old_ids() {
        let mut d = Dedup::default();
        assert!(d.insert("a"));
        assert!(!d.insert("a"));
        for i in 0..DEDUP_WINDOW {
            d.insert(&i.to_string());
        }
        assert!(d.insert("a"), "evicted ids may be seen again");
    }

    #[test]
    fn only_kick_chat_servers_are_accepted() {
        let e = ChatEndpoints::default();
        let ok = Url::parse("wss://realtime.us-west-2.platform.kick.com/connection/websocket").unwrap();
        assert!(e.check_socket_url(&ok).is_ok());
        for bad in ["wss://evil.example/ws", "wss://kick.com.evil.example/ws", "ws://realtime.kick.com/ws"] {
            assert!(e.check_socket_url(&Url::parse(bad).unwrap()).is_err(), "{bad}");
        }
    }

    #[test]
    fn lines_round_trip_and_damage_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(CHAT_FILE);
        let msg = ChatLine::Msg { at: Utc::now(), recv: Utc::now(), id: "x".into(), user: "u".into(), text: "hi".into() };
        let status = ChatLine::Status { recv: Utc::now(), connected: true, reason: None };
        let mut text = String::new();
        for l in [&msg, &status] {
            text.push_str(&serde_json::to_string(l).unwrap());
            text.push('\n');
        }
        text.push_str("{\"type\":\"msg\",\"at\":"); // torn line
        std::fs::write(&p, text).unwrap();
        assert_eq!(read_chat(&p).unwrap(), vec![msg, status]);
    }
}
