//! Structured answers from a language model: `POST /v1/responses` with a
//! strict JSON schema (`text.format = json_schema`), so the answer always
//! parses into the expected shape.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{Error, OpenAiClient, Result};

/// One request for a JSON answer.
#[derive(Debug, Clone)]
pub struct JsonRequest<'a> {
    pub model: &'a str,
    /// The system / developer instructions.
    pub instructions: &'a str,
    /// The user input.
    pub input: &'a str,
    /// Name of the schema (letters, digits, `_`, `-`).
    pub schema_name: &'a str,
    /// A strict JSON schema: every property required, no additional properties.
    pub schema: &'a Value,
    /// `none`, `low`, `medium`, `high`, ... for reasoning models; `None`
    /// leaves it out (models without reasoning reject it).
    pub reasoning_effort: Option<&'a str>,
    /// Upper bound for the answer *including* reasoning tokens.
    pub max_output_tokens: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct JsonResponse {
    /// The answer, matching the schema.
    pub value: Value,
    /// The model that answered (may be a dated snapshot of the one asked for).
    pub model: String,
    pub usage: Usage,
}

impl JsonRequest<'_> {
    /// The request body.
    pub fn body(&self) -> Value {
        let mut b = json!({
            "model": self.model,
            "instructions": self.instructions,
            "input": self.input,
            "store": false,
            "max_output_tokens": self.max_output_tokens.max(16),
            "text": {
                "format": {
                    "type": "json_schema",
                    "name": self.schema_name,
                    "schema": self.schema,
                    "strict": true,
                }
            },
        });
        if let Some(e) = self.reasoning_effort.filter(|e| !e.trim().is_empty()) {
            b["reasoning"] = json!({ "effort": e.trim() });
        }
        b
    }
}

impl OpenAiClient {
    /// Asks `req.model` for an answer matching `req.schema`, retrying rate
    /// limits and server errors.
    pub async fn respond_json(&self, req: &JsonRequest<'_>, cancel: &CancellationToken) -> Result<JsonResponse> {
        if req.model.trim().is_empty() {
            return Err(Error::Invalid("no model given".into()));
        }
        let body = req.body();
        self.with_retries("model request", cancel, || async {
            // Reasoning over a long transcript can take minutes.
            let r = self.http().post(self.endpoint("responses")).json(&body).timeout(Duration::from_secs(600));
            let (_, bytes) = self.send(r).await?;
            parse_response(&bytes).map_err(|e| (e, None))
        })
        .await
    }
}

/// Extracts the JSON answer from a `/v1/responses` reply.
pub fn parse_response(body: &[u8]) -> Result<JsonResponse> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default)]
        model: String,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        incomplete_details: Option<Incomplete>,
        #[serde(default)]
        output: Vec<Item>,
        #[serde(default)]
        usage: Option<RawUsage>,
    }
    #[derive(Deserialize)]
    struct Incomplete {
        reason: Option<String>,
    }
    #[derive(Deserialize)]
    struct Item {
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        content: Vec<Part>,
    }
    #[derive(Deserialize)]
    struct Part {
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        refusal: Option<String>,
    }
    #[derive(Deserialize)]
    struct RawUsage {
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
    }
    let reply: Reply = serde_json::from_slice(body).map_err(|_| Error::Protocol("unreadable model response".into()))?;
    let clean = |s: &str| s.chars().filter(|c| !c.is_control()).take(300).collect::<String>();
    let mut text = String::new();
    for part in reply.output.iter().filter(|i| i.kind == "message").flat_map(|i| &i.content) {
        match part.kind.as_str() {
            "refusal" => return Err(Error::Refused(clean(part.refusal.as_deref().unwrap_or("no reason given")))),
            "output_text" => text.push_str(part.text.as_deref().unwrap_or_default()),
            _ => {}
        }
    }
    if reply.status.as_deref() == Some("incomplete") {
        let reason = reply.incomplete_details.and_then(|d| d.reason).unwrap_or_else(|| "incomplete".into());
        return Err(Error::Incomplete(clean(&reason)));
    }
    if let Some(s) = reply.status.as_deref().filter(|s| *s != "completed") {
        return Err(Error::Protocol(format!("response status `{}`", clean(s))));
    }
    if text.trim().is_empty() {
        return Err(Error::Protocol("the model returned no text".into()));
    }
    let value: Value =
        serde_json::from_str(&text).map_err(|_| Error::Protocol("the model's answer is not valid JSON".into()))?;
    let usage = reply.usage.map(|u| Usage { input_tokens: u.input_tokens, output_tokens: u.output_tokens }).unwrap_or_default();
    Ok(JsonResponse { value, model: reply.model, usage })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_is_a_strict_schema_request() {
        let schema = json!({"type": "object", "properties": {}, "required": [], "additionalProperties": false});
        let r = JsonRequest {
            model: "gpt-6.2-sol",
            instructions: "be brief",
            input: "hi",
            schema_name: "moments",
            schema: &schema,
            reasoning_effort: Some("medium"),
            max_output_tokens: 8000,
        };
        let b = r.body();
        assert_eq!(b["text"]["format"]["type"], "json_schema");
        assert_eq!(b["text"]["format"]["strict"], true);
        assert_eq!(b["store"], false);
        assert_eq!(b["reasoning"]["effort"], "medium");
        let r = JsonRequest { reasoning_effort: None, ..r };
        assert!(r.body().get("reasoning").is_none());
    }

    #[test]
    fn answers_refusals_and_cutoffs() {
        let ok = br#"{"model":"gpt-6.2-sol-2026-10-01","status":"completed","output":[
            {"type":"reasoning","summary":[]},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"{\"moments\":[]}","annotations":[]}]}],
            "usage":{"input_tokens":1200,"output_tokens":300,"total_tokens":1500}}"#;
        let r = parse_response(ok).unwrap();
        assert_eq!(r.value, json!({"moments": []}));
        assert_eq!(r.usage, Usage { input_tokens: 1200, output_tokens: 300 });
        let refused = br#"{"status":"completed","output":[{"type":"message","content":[{"type":"refusal","refusal":"I can't help with that."}]}]}"#;
        assert!(matches!(parse_response(refused), Err(Error::Refused(m)) if m.contains("can't")));
        let cut = br#"{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]}"#;
        assert!(matches!(parse_response(cut), Err(Error::Incomplete(r)) if r == "max_output_tokens"));
        let junk = br#"{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"not json"}]}]}"#;
        assert!(matches!(parse_response(junk), Err(Error::Protocol(_))));
    }
}
