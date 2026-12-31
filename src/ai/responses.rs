//! Stateless Responses text and structured output. Its allowlist is intentionally
//! narrower than Chat: a deployment credential must not give unrelated callers
//! access to each other's conversations, stored responses, files or tools.
mod events;
#[cfg(test)]
mod tests;

use super::adapters::{JSON_LIMIT, TIMEOUT, response_media};
use crate::{llm::ReportedUsage, model::AiTarget};
use anyhow::{Result, bail, ensure};
use axum::{
    body::{Body, to_bytes},
    response::Response,
};
use http::header::{CACHE_CONTROL, CONTENT_TYPE};
use serde::{Serializer, ser::SerializeMap};
use serde_json::{Map, Value, json};
use std::io;
use tokio::time::timeout;

fn only(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|m| m.keys().all(|k| keys.contains(&k.as_str())))
}

fn text(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
}

fn message(v: &Value) -> bool {
    only(v, &["type", "role", "content"])
        && v.get("type").is_none_or(|t| t == "message")
        && matches!(
            v["role"].as_str(),
            Some("system" | "developer" | "assistant" | "user")
        )
        && (text(&v["content"])
            || v["content"].as_array().is_some_and(|parts| {
                !parts.is_empty()
                    && parts.iter().all(|part| {
                        only(part, &["type", "text"])
                            && part["type"] == "input_text"
                            && text(&part["text"])
                    })
            }))
}

const FORMAT_LIMIT: usize = 64 * 1024;

// Count actual compact, escaped UTF-8 bytes without allocating a second copy
// of an untrusted, possibly oversized schema.
struct Budget(usize);

impl io::Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::WriteZero)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn output_format(text: &Value) -> bool {
    if !only(text, &["format"]) {
        return false;
    }
    let format = &text["format"];
    match format["type"].as_str() {
        Some("text" | "json_object") => only(format, &["type"]),
        Some("json_schema") => {
            only(format, &["type", "name", "description", "schema", "strict"])
                && format["name"].as_str().is_some_and(valid_name)
                && format["schema"].as_object().is_some_and(|s| !s.is_empty())
                && format.get("description").is_none_or(Value::is_string)
                && format.get("strict").is_none_or(Value::is_boolean)
                && serde_json::to_writer(Budget(FORMAT_LIMIT), format).is_ok()
        }
        _ => false,
    }
}

/// Validated once per request. Only borrowed until the last provider attempt.
pub(super) struct Input<'a>(&'a Map<String, Value>);

impl<'a> Input<'a> {
    pub(super) fn parse(input: &'a Value) -> Result<Self> {
        let fields = input
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("expected response input"))?;
        for (key, value) in fields {
            let valid = match key.as_str() {
                "model" => text(value),
                "input" => {
                    text(value)
                        || value
                            .as_array()
                            .is_some_and(|items| !items.is_empty() && items.iter().all(message))
                }
                "text" => output_format(value),
                "instructions" => value.is_string(),
                "temperature" => value.as_f64().is_some_and(|t| (0.0..=2.0).contains(&t)),
                "top_p" => value.as_f64().is_some_and(|p| (0.0..=1.0).contains(&p)),
                "max_output_tokens" => value
                    .as_u64()
                    .is_some_and(|n| (1..=u32::MAX as u64).contains(&n)),
                "stream" => value.is_boolean(),
                "store" | "background" => value == false,
                _ => false,
            };
            ensure!(valid, "unsupported response parameter");
        }
        ensure!(fields.contains_key("model") && fields.contains_key("input"));
        Ok(Self(fields))
    }

    pub(super) fn encode(&self, target: &AiTarget) -> Result<(String, Vec<u8>)> {
        ensure!(target.provider == "openai" && target.task == "responses");
        ensure!(self.0["model"] == target.alias);
        let mut bytes = Vec::new();
        let mut serializer = serde_json::Serializer::new(&mut bytes);
        let mut body = serializer.serialize_map(None)?;
        for (key, value) in self.0 {
            if !matches!(key.as_str(), "model" | "store") {
                body.serialize_entry(key, value)?;
            }
        }
        body.serialize_entry("model", &target.model)?;
        body.serialize_entry("store", &false)?;
        body.end()?;
        let base = match target.base_path.as_str() {
            "" => "/v1",
            "/" => "",
            p => p,
        };
        Ok((format!("{base}/responses"), bytes))
    }
}

// Preserve a stable local identity across snapshot and delta events. No
// provider response or item ID can be used as a handle in another request.
struct Output {
    alias: String,
    id: String,
    created: i64,
}

impl Output {
    fn new(target: &AiTarget) -> Self {
        Self {
            alias: target.alias.clone(),
            id: format!("resp_{}", uuid::Uuid::new_v4().simple()),
            created: chrono::Utc::now().timestamp(),
        }
    }

    fn item_id(&self, index: u64) -> String {
        format!("msg_{}_{index}", &self.id[5..])
    }

    fn part(part: &Value) -> Result<Value> {
        match part["type"].as_str() {
            Some("output_text") if part["text"].is_string() => Ok(json!({
                "type":"output_text", "text":part["text"], "annotations":[], "logprobs":[]
            })),
            Some("refusal") if part["refusal"].is_string() => Ok(json!({
                "type":"refusal","refusal":part["refusal"]
            })),
            _ => bail!("invalid response content"),
        }
    }

    fn item(&self, item: &Value, index: u64, status: &str) -> Result<Value> {
        ensure!(item.is_object() && item["error"].is_null());
        if item["type"] == "reasoning" {
            // Keep output indexes stable, but neither expose opaque handles
            // nor return provider-private reasoning or encrypted history.
            return Ok(json!({"type":"reasoning","id":self.item_id(index),"summary":[]}));
        }
        ensure!(item["type"] == "message" && item["role"] == "assistant");
        let parts = item["content"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("missing response content"))?;
        let content = parts.iter().map(Self::part).collect::<Result<Vec<_>>>()?;
        let mut message =
            json!({"id":self.item_id(index), "type":"message","role":"assistant","status":status});
        message["content"] = Value::Array(content);
        Ok(message)
    }

    fn project(&self, value: &Value, status: &str) -> Result<Value> {
        ensure!(
            value.is_object()
                && value["object"] == "response"
                && value["error"].is_null()
                && value["status"] == status
        );
        let items = value["output"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("missing response output"))?;
        let output = items
            .iter()
            .enumerate()
            .map(|(i, item)| self.item(item, i as u64, status))
            .collect::<Result<Vec<_>>>()?;
        let mut result = json!({
            "id":self.id, "object":"response", "created_at":self.created,
            "model":self.alias,"status":status,"error":null,"store":false,"background":false,
            "usage":null, "incomplete_details":null,
            "instructions":null,"metadata":{},"tools":[],"tool_choice":"none","parallel_tool_calls":false
        });
        result["output"] = Value::Array(output);
        if status == "incomplete"
            && let Some(reason @ ("max_output_tokens" | "content_filter")) =
                value["incomplete_details"]["reason"].as_str()
        {
            result["incomplete_details"] = json!({"reason":reason});
        }
        let usage = &value["usage"];
        if status != "in_progress" && !usage.is_null() {
            let (Some(input), Some(output)) = (
                usage["input_tokens"].as_u64(),
                usage["output_tokens"].as_u64(),
            ) else {
                bail!("invalid response usage")
            };
            let total = input
                .checked_add(output)
                .ok_or_else(|| anyhow::anyhow!("invalid total tokens"))?;
            result["usage"] = json!({
                "input_tokens":input,"output_tokens":output,"total_tokens":total,
                "input_tokens_details":{"cached_tokens":usage["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0)},
                "output_tokens_details":{"reasoning_tokens":usage["output_tokens_details"]["reasoning_tokens"].as_u64().unwrap_or(0)}
            });
        }
        Ok(result)
    }
}

pub(super) async fn decode(
    target: &AiTarget,
    response: Response,
    stream: bool,
) -> Result<Response> {
    ensure!(target.provider == "openai" && target.task == "responses");
    let media = response_media(&response, stream)?;
    let output = Output::new(target);
    let body = response.into_body();
    let mut reply = Response::builder()
        .header(CONTENT_TYPE, media)
        .header(CACHE_CONTROL, "no-store");
    let out = if stream {
        let usage = crate::llm::StreamUsage::default();
        reply = reply.extension(usage.clone());
        events::translate(body, output, usage)
    } else {
        let bytes = timeout(TIMEOUT, to_bytes(body, JSON_LIMIT)).await??;
        ensure!(super::json_within_budget(&bytes, 262_144));
        let value: Value = serde_json::from_slice(&bytes)?;
        drop(bytes);
        let Some(status @ ("completed" | "incomplete")) = value["status"].as_str() else {
            bail!("invalid response status")
        };
        let result = output.project(&value, status)?;
        drop(value);
        let usage = &result["usage"];
        if let (Some(input), Some(output)) = (
            usage["input_tokens"].as_u64(),
            usage["output_tokens"].as_u64(),
        ) {
            reply = reply.extension(ReportedUsage(input, output));
        }
        Body::from(serde_json::to_vec(&result)?)
    };
    Ok(reply.body(out)?)
}
