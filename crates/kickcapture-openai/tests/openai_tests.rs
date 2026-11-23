//! Against a fake OpenAI endpoint: request shape per model, retries, errors.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use kickcapture_openai::{Error, OpenAiClient, Request, wav::encode_mono_pcm16};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Mock {
    replies: VecDeque<(u16, &'static str)>,
    requests: Vec<(String, String)>, // (headers, body)
}

async fn serve(mock: Arc<Mutex<Mock>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let mock = Arc::clone(&mock);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                let head_end = loop {
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .map_or(0, |v| v.trim().parse().unwrap());
                while buf.len() < head_end + 4 + len {
                    let n = sock.read(&mut tmp).await.unwrap();
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = String::from_utf8_lossy(&buf[head_end + 4..]).into_owned();
                let (status, reply) = {
                    let mut m = mock.lock().unwrap();
                    m.requests.push((String::from_utf8_lossy(&buf[..head_end]).into_owned(), body));
                    m.replies.pop_front().unwrap_or((500, "{}"))
                };
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}/v1/")
}

const WHISPER: &str = r#"{"text":"No way!","language":"english","duration":1.0,
  "segments":[{"id":0,"seek":0,"start":0.1,"end":0.9,"text":" No way!","tokens":[],"temperature":0,"avg_logprob":0,"compression_ratio":1,"no_speech_prob":0.01}],
  "words":[{"word":"No","start":0.1,"end":0.4},{"word":"way","start":0.4,"end":0.9}]}"#;

fn request<'a>(model: &'a str, audio: Vec<u8>) -> Request<'a> {
    Request {
        model,
        audio,
        file_name: "clip.wav",
        content_type: "audio/wav",
        language: Some("en"),
        prompt: Some("Livestream by xqc"),
    }
}

/// Multipart form field values by name.
fn field(body: &str, name: &str) -> Vec<String> {
    body.split(&format!("name=\"{name}\""))
        .skip(1)
        .filter_map(|p| p.split("\r\n\r\n").nth(1).and_then(|v| v.split("\r\n").next()).map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn whisper_asks_for_timestamps_and_retries_rate_limits() {
    let mock = Arc::new(Mutex::new(Mock::default()));
    mock.lock().unwrap().replies.extend([(429, r#"{"error":{"message":"slow down"}}"#), (500, "{}"), (200, WHISPER)]);
    let base = serve(Arc::clone(&mock)).await;
    let c = OpenAiClient::new("sk-test-key".into(), &base, Duration::from_secs(5)).unwrap();
    let audio = encode_mono_pcm16(&[0.0; 4800], 48_000);

    let t = c.transcribe(&request("whisper-1", audio), &CancellationToken::new()).await.unwrap();

    assert_eq!(t.text, "No way!");
    assert_eq!(t.segments.len(), 1);
    assert_eq!(t.words.len(), 2);
    let m = mock.lock().unwrap();
    assert_eq!(m.requests.len(), 3, "two retries");
    let (head, body) = &m.requests[2];
    assert!(head.starts_with("POST /v1/audio/transcriptions "), "{head}");
    assert!(head.to_lowercase().contains("authorization: bearer sk-test-key"));
    assert_eq!(field(body, "model"), ["whisper-1"]);
    assert_eq!(field(body, "response_format"), ["verbose_json"]);
    assert_eq!(field(body, "timestamp_granularities[]"), ["segment", "word"]);
    assert_eq!(field(body, "language"), ["en"]);
    assert_eq!(field(body, "prompt"), ["Livestream by xqc"]);
    assert!(body.contains("filename=\"clip.wav\"") && body.contains("Content-Type: audio/wav"));
    // The key is only ever in the header.
    assert!(!body.contains("sk-test-key"));
}

#[tokio::test]
async fn gpt_models_get_plain_json() {
    let mock = Arc::new(Mutex::new(Mock::default()));
    mock.lock().unwrap().replies.push_back((200, r#"{"text":"No way!","usage":{"type":"tokens","input_tokens":3,"output_tokens":2,"total_tokens":5}}"#));
    let base = serve(Arc::clone(&mock)).await;
    let c = OpenAiClient::new("sk-test-key".into(), &base, Duration::from_secs(5)).unwrap();

    let t = c.transcribe(&request("gpt-transcribe", vec![0; 100]), &CancellationToken::new()).await.unwrap();

    assert_eq!(t.text, "No way!");
    assert!(!t.has_timestamps());
    let m = mock.lock().unwrap();
    let body = &m.requests[0].1;
    assert_eq!(field(body, "model"), ["gpt-transcribe"]);
    assert_eq!(field(body, "response_format"), ["json"]);
    assert!(field(body, "timestamp_granularities[]").is_empty());
}

#[tokio::test]
async fn bad_keys_and_bad_requests_are_not_retried() {
    let mock = Arc::new(Mutex::new(Mock::default()));
    mock.lock().unwrap().replies.extend([
        (401, r#"{"error":{"message":"Incorrect API key provided: sk-tes***key"}}"#),
        (400, r#"{"error":{"message":"Invalid file format."}}"#),
    ]);
    let base = serve(Arc::clone(&mock)).await;
    let c = OpenAiClient::new("sk-test-key".into(), &base, Duration::from_secs(5)).unwrap();
    let cancel = CancellationToken::new();

    let e = c.transcribe(&request("whisper-1", vec![0; 10]), &cancel).await.unwrap_err();
    assert!(matches!(e, Error::Unauthorized(401)), "{e}");
    let e = c.transcribe(&request("whisper-1", vec![0; 10]), &cancel).await.unwrap_err();
    assert!(e.to_string().contains("Invalid file format"), "{e}");
    assert_eq!(mock.lock().unwrap().requests.len(), 2);

    let too_big = vec![0u8; kickcapture_openai::MAX_UPLOAD_BYTES + 1];
    assert!(matches!(c.transcribe(&request("whisper-1", too_big), &cancel).await, Err(Error::Invalid(_))));
    assert_eq!(mock.lock().unwrap().requests.len(), 2, "never sent");
}

#[tokio::test]
async fn structured_answers_are_requested_strictly_and_retried() {
    use kickcapture_openai::responses::JsonRequest;
    let mock = Arc::new(Mutex::new(Mock::default()));
    let answer = r#"{"model":"gpt-6.2-sol-2026-10-01","status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"{\"moments\":[]}"}]}],"usage":{"input_tokens":10,"output_tokens":4}}"#;
    mock.lock().unwrap().replies.extend([(503, "{}"), (200, answer)]);
    let base = serve(Arc::clone(&mock)).await;
    let c = OpenAiClient::new("sk-test-key".into(), &base, Duration::from_secs(5)).unwrap();
    let schema = serde_json::json!({"type":"object","additionalProperties":false,"required":["moments"],"properties":{"moments":{"type":"array","items":{"type":"string"}}}});
    let req = JsonRequest {
        model: "gpt-6.2-sol",
        instructions: "Find moments.",
        input: "Section 00:00:00 to 00:15:00",
        schema_name: "clip_moments",
        schema: &schema,
        reasoning_effort: Some("medium"),
        max_output_tokens: 16000,
    };

    let r = c.respond_json(&req, &CancellationToken::new()).await.unwrap();

    assert_eq!(r.value, serde_json::json!({"moments": []}));
    assert_eq!(r.usage.input_tokens, 10);
    let m = mock.lock().unwrap();
    assert_eq!(m.requests.len(), 2, "503 retried");
    let (head, body) = &m.requests[1];
    assert!(head.starts_with("POST /v1/responses "), "{head}");
    let b: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(b["text"]["format"]["strict"], true);
    assert_eq!(b["text"]["format"]["name"], "clip_moments");
    assert_eq!(b["store"], false);
    assert_eq!(b["reasoning"]["effort"], "medium");
    assert!(!body.contains("sk-test-key"));
}
