//! One-shot HTTP listener on 127.0.0.1 that receives the OAuth redirect
//! (RFC 8252 section 7.3). It answers only `GET /?code=..&state=..` with the
//! expected `state`; anything else gets an error page and is ignored, so a
//! stray or forged request cannot end the sign-in.

use std::time::Duration;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

const MAX_REQUEST_HEAD: usize = 16 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub(crate) struct Loopback {
    listener: TcpListener,
    port: u16,
}

/// What the browser delivered.
enum Callback {
    Code(String),
    Denied(String),
    /// Not the redirect we are waiting for.
    Ignore,
}

impl Loopback {
    /// Binds `127.0.0.1:port` (`0` = any free port).
    pub(crate) async fn bind(port: u16) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|e| Error::io(format!("listening on 127.0.0.1:{port}"), e))?;
        let port = listener.local_addr().map_err(|e| Error::io("reading the listener address", e))?.port();
        Ok(Self { listener, port })
    }

    pub(crate) fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Waits for the redirect carrying `state` and returns its code.
    pub(crate) async fn wait_for_code(&self, state: &str, timeout: Duration, cancel: &CancellationToken) -> Result<String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let (stream, _) = tokio::select! {
                () = cancel.cancelled() => return Err(Error::Cancelled),
                () = tokio::time::sleep_until(deadline) => {
                    return Err(Error::OAuth("timed out waiting for the browser sign-in".into()));
                }
                r = self.listener.accept() => r.map_err(|e| Error::io("accepting the browser connection", e))?,
            };
            match handle(stream, state).await {
                Callback::Code(code) => return Ok(code),
                Callback::Denied(why) => return Err(Error::OAuth(why)),
                Callback::Ignore => {}
            }
        }
    }
}

async fn handle(mut stream: TcpStream, state: &str) -> Callback {
    let Ok(Some(target)) = tokio::time::timeout(READ_TIMEOUT, read_target(&mut stream)).await else {
        respond(&mut stream, "400 Bad Request", "Bad request.").await;
        return Callback::Ignore;
    };
    let outcome = parse_callback(&target, state);
    match &outcome {
        Callback::Code(_) => {
            respond(&mut stream, "200 OK", "Sign-in received. You can close this tab and return to KickCapture.").await;
        }
        Callback::Denied(_) => {
            respond(&mut stream, "200 OK", "Sign-in was not completed. You can close this tab.").await;
        }
        Callback::Ignore => respond(&mut stream, "404 Not Found", "Not found.").await,
    }
    outcome
}

/// Reads the request head and returns the request target of a `GET`.
async fn read_target(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        if buf.len() >= MAX_REQUEST_HEAD {
            return None;
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = std::str::from_utf8(&buf).ok()?;
    let mut parts = head.lines().next()?.split(' ');
    match (parts.next(), parts.next()) {
        (Some("GET"), Some(target)) => Some(target.to_owned()),
        _ => None,
    }
}

fn parse_callback(target: &str, state: &str) -> Callback {
    let Some((path, query)) = target.split_once('?') else { return Callback::Ignore };
    if path != "/" {
        return Callback::Ignore;
    }
    let (mut code, mut got_state, mut error) = (None, None, None);
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match &*k {
            "code" => code = Some(v.into_owned()),
            "state" => got_state = Some(v.into_owned()),
            "error" => error = Some(v.into_owned()),
            _ => {}
        }
    }
    if !got_state.is_some_and(|s| constant_time_eq(s.as_bytes(), state.as_bytes())) {
        return Callback::Ignore;
    }
    match (code, error) {
        (_, Some(e)) if e == "access_denied" => Callback::Denied("access was denied in the browser".into()),
        (_, Some(e)) => Callback::Denied(format!("Google returned `{}`", sanitize(&e))),
        (Some(c), None) if !c.is_empty() => Callback::Code(c),
        _ => Callback::Ignore,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Keeps attacker-controlled text short and printable.
fn sanitize(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')).take(64).collect()
}

async fn respond(stream: &mut TcpStream, status: &str, message: &str) {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>KickCapture</title></head>\
         <body style=\"font-family:system-ui,sans-serif;margin:3rem\"><p>{message}</p></body></html>"
    );
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_matching_redirect_counts() {
        assert!(matches!(parse_callback("/?code=abc&state=s1", "s1"), Callback::Code(c) if c == "abc"));
        assert!(matches!(parse_callback("/?code=abc&state=s2", "s1"), Callback::Ignore));
        assert!(matches!(parse_callback("/?code=abc", "s1"), Callback::Ignore));
        assert!(matches!(parse_callback("/favicon.ico", "s1"), Callback::Ignore));
        assert!(matches!(parse_callback("/other?code=abc&state=s1", "s1"), Callback::Ignore));
        assert!(matches!(parse_callback("/?error=access_denied&state=s1", "s1"), Callback::Denied(_)));
        // A forged error without the right state must not abort the sign-in.
        assert!(matches!(parse_callback("/?error=access_denied&state=x", "s1"), Callback::Ignore));
        assert!(
            matches!(parse_callback("/?error=%3Cscript%3E&state=s1", "s1"), Callback::Denied(m) if !m.contains('<'))
        );
    }

    #[tokio::test]
    async fn receives_the_code_and_ignores_strays() {
        let lb = Loopback::bind(0).await.unwrap();
        let base = lb.redirect_uri();
        let client = reqwest::Client::new();
        let sender = tokio::spawn(async move {
            let stray = client.get(format!("{base}/favicon.ico")).send().await.unwrap();
            assert_eq!(stray.status(), 404);
            let forged = client.get(format!("{base}/?code=evil&state=wrong")).send().await.unwrap();
            assert_eq!(forged.status(), 404);
            let ok = client.get(format!("{base}/?code=4%2Fgood&state=expected")).send().await.unwrap();
            assert_eq!(ok.status(), 200);
        });
        let code = lb.wait_for_code("expected", Duration::from_secs(10), &CancellationToken::new()).await.unwrap();
        assert_eq!(code, "4/good");
        sender.await.unwrap();
    }

    #[tokio::test]
    async fn times_out_and_cancels() {
        let lb = Loopback::bind(0).await.unwrap();
        let r = lb.wait_for_code("s", Duration::from_millis(50), &CancellationToken::new()).await;
        assert!(matches!(r, Err(Error::OAuth(_))));
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(matches!(lb.wait_for_code("s", Duration::from_secs(5), &cancel).await, Err(Error::Cancelled)));
    }
}
