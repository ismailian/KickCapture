//! A small fake of Google's OAuth token endpoint and the YouTube resumable
//! upload API, with injectable faults.

#![allow(dead_code)]

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fault {
    /// Store half the chunk (rounded down to 256 KiB), then drop the connection.
    Reset,
    /// Answer with this status and a Google error body.
    Status(u16, &'static str),
    /// The session disappears (404).
    Expire,
    /// Every issued access token stops working (401).
    RevokeAccess,
}

#[derive(Debug, Default)]
pub struct Session {
    pub data: Vec<u8>,
    pub total: u64,
    pub content_type: String,
    pub expired: bool,
}

#[derive(Debug, Default)]
pub struct State {
    pub challenge: Option<String>,
    pub valid_access: HashSet<String>,
    pub next_token: u32,
    pub revoked_refresh: HashSet<String>,
    pub refreshes: u32,
    pub revocations: u32,
    pub sessions: Vec<Session>,
    pub metadata: Vec<serde_json::Value>,
    pub query_strings: Vec<String>,
    pub chunk_puts: u32,
    pub status_queries: u32,
    /// Faults for the n-th chunk PUT (0-based, counted across sessions).
    pub chunk_faults: HashMap<u32, Fault>,
    pub start_faults: VecDeque<Fault>,
}

pub struct MockGoogle {
    pub addr: SocketAddr,
    pub state: Arc<Mutex<State>>,
}

impl MockGoogle {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State::default()));
        state.lock().unwrap().valid_access.insert("at-initial".into());
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else { return };
                let st = Arc::clone(&st);
                tokio::spawn(async move {
                    let _ = handle(sock, st, addr).await;
                });
            }
        });
        Self { addr, state }
    }

    pub fn endpoints(&self) -> kickcapture_youtube::Endpoints {
        let u = |p: &str| url::Url::parse(&format!("http://{}/{p}", self.addr)).unwrap();
        kickcapture_youtube::Endpoints { authorize: u("auth"), token: u("token"), revoke: u("revoke"), upload: u("") }
    }

    pub fn s(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
    /// Body bytes announced but possibly not yet read.
    sock: TcpStream,
}

async fn read_request(mut sock: TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?.to_owned();
    let (path, query) = target.split_once('?').map_or((target.clone(), String::new()), |(p, q)| (p.into(), q.into()));
    let headers: HashMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    Some(Request { method, path, query, headers, body, sock })
}

async fn reply(sock: &mut TcpStream, status: u16, headers: &[(&str, String)], body: &str) {
    let mut out = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    out.push_str(body);
    let _ = sock.write_all(out.as_bytes()).await;
    let _ = sock.shutdown().await;
}

fn google_error(status: u16, reason: &str) -> String {
    serde_json::json!({"error": {"code": status, "message": format!("mock {reason}"), "errors": [{"reason": reason}]}})
        .to_string()
}

fn form(body: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

fn issue_access(st: &mut State) -> String {
    st.next_token += 1;
    let t = format!("at-{}", st.next_token);
    st.valid_access.insert(t.clone());
    t
}

async fn handle(sock: TcpStream, state: Arc<Mutex<State>>, addr: SocketAddr) -> Option<()> {
    let mut req = read_request(sock).await?;
    let authorized = |st: &State| {
        req.headers
            .get("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|t| st.valid_access.contains(t))
    };
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/token") => {
            let f = form(&req.body);
            let (status, body) = {
                let mut st = state.lock().unwrap();
                assert_eq!(f.get("client_secret").map(String::as_str), Some("test-secret"));
                match f.get("grant_type").map(String::as_str) {
                    Some("authorization_code") => {
                        let verifier = f.get("code_verifier").cloned().unwrap_or_default();
                        let challenge = URL_SAFE_NO_PAD.encode(aws_lc_rs_digest(&verifier));
                        if f.get("code").map(String::as_str) != Some("good-code")
                            || st.challenge.as_deref() != Some(challenge.as_str())
                        {
                            (400, r#"{"error":"invalid_grant","error_description":"bad code or verifier"}"#.to_owned())
                        } else {
                            let at = issue_access(&mut st);
                            (200, serde_json::json!({
                                "access_token": at, "expires_in": 3599, "refresh_token": "rt-1",
                                "scope": kickcapture_youtube::UPLOAD_SCOPE, "token_type": "Bearer"
                            }).to_string())
                        }
                    }
                    Some("refresh_token") => {
                        let rt = f.get("refresh_token").cloned().unwrap_or_default();
                        if st.revoked_refresh.contains(&rt) {
                            (400, r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#.to_owned())
                        } else {
                            st.refreshes += 1;
                            let at = issue_access(&mut st);
                            (200, serde_json::json!({"access_token": at, "expires_in": 3599}).to_string())
                        }
                    }
                    _ => (400, r#"{"error":"unsupported_grant_type"}"#.to_owned()),
                }
            };
            reply(&mut req.sock, status, &[], &body).await;
        }
        ("POST", "/revoke") => {
            state.lock().unwrap().revocations += 1;
            reply(&mut req.sock, 200, &[], "").await;
        }
        ("POST", "/upload/youtube/v3/videos") => {
            let resp = {
                let mut st = state.lock().unwrap();
                if !authorized(&st) {
                    (401, vec![], google_error(401, "authError"))
                } else if let Some(Fault::Status(code, reason)) = st.start_faults.pop_front() {
                    (code, vec![], google_error(code, reason))
                } else {
                    st.query_strings.push(req.query.clone());
                    st.metadata.push(serde_json::from_slice(&req.body).unwrap());
                    let total: u64 = req.headers["x-upload-content-length"].parse().unwrap();
                    let content_type = req.headers["x-upload-content-type"].clone();
                    st.sessions.push(Session { data: Vec::new(), total, content_type, expired: false });
                    let id = st.sessions.len() - 1;
                    let loc = format!("http://{addr}/upload/youtube/v3/videos?uploadType=resumable&upload_id=s{id}");
                    (200, vec![("Location", loc)], String::new())
                }
            };
            reply(&mut req.sock, resp.0, &resp.1, &resp.2).await;
        }
        ("PUT", "/upload/youtube/v3/videos") => {
            let id: usize = form(req.query.as_bytes())["upload_id"].trim_start_matches('s').parse().unwrap();
            let range = req.headers.get("content-range").cloned().unwrap_or_default();
            let mut reset = false;
            let resp = {
                let mut st = state.lock().unwrap();
                let fault = if range.starts_with("bytes */") {
                    st.status_queries += 1;
                    None
                } else {
                    let n = st.chunk_puts;
                    st.chunk_puts += 1;
                    st.chunk_faults.remove(&n)
                };
                if fault == Some(Fault::RevokeAccess) {
                    st.valid_access.clear();
                }
                if st.sessions[id].expired || fault == Some(Fault::Expire) {
                    st.sessions[id].expired = true;
                    (404, vec![], google_error(404, "notFound"))
                } else if !authorized(&st) {
                    (401, vec![], google_error(401, "authError"))
                } else if let Some(Fault::Status(code, reason)) = fault {
                    (code, vec![], google_error(code, reason))
                } else {
                    let s = &mut st.sessions[id];
                    if let Some(spec) = range.strip_prefix("bytes ").filter(|r| !r.starts_with('*')) {
                        let (span, total) = spec.split_once('/').unwrap();
                        let (a, b) = span.split_once('-').unwrap();
                        let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
                        assert_eq!(total.parse::<u64>().unwrap(), s.total);
                        assert_eq!(req.body.len(), b - a + 1, "body length matches Content-Range");
                        assert!(a <= s.data.len(), "chunk starts past the stored data");
                        let body = if fault == Some(Fault::Reset) {
                            reset = true;
                            let keep = (req.body.len() / 2) / (256 * 1024) * (256 * 1024);
                            &req.body[..keep]
                        } else {
                            &req.body[..]
                        };
                        s.data.truncate(a);
                        s.data.extend_from_slice(body);
                    }
                    if s.data.len() as u64 == s.total {
                        (200, vec![], serde_json::json!({"id": format!("vid{id}"), "kind": "youtube#video"}).to_string())
                    } else if s.data.is_empty() {
                        (308, vec![], String::new())
                    } else {
                        (308, vec![("Range", format!("bytes=0-{}", s.data.len() - 1))], String::new())
                    }
                }
            };
            if reset {
                // Drop the connection without any response.
                drop(req.sock);
                return Some(());
            }
            reply(&mut req.sock, resp.0, &resp.1, &resp.2).await;
        }
        _ => reply(&mut req.sock, 404, &[], "").await,
    }
    Some(())
}

fn aws_lc_rs_digest(v: &str) -> Vec<u8> {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, v.as_bytes()).as_ref().to_vec()
}
