//! Protocol translation for explicitly opted-in model deployments.
//! The request URI and response headers are constructed here, never copied
//! from either peer. Streaming conversion runs under downstream backpressure.
mod anthropic;
mod gemini;
mod openai;
pub(super) mod sse;
#[cfg(test)]
mod tests;

use crate::model::AiTarget;
use anyhow::{Result, bail, ensure};
use axum::{
    body::{Body, to_bytes},
    response::Response,
};
use http::header::{CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;

pub(super) const JSON_LIMIT: usize = 8 * 1024 * 1024;
pub(super) const TIMEOUT: Duration = Duration::from_secs(120);
const JSON: &str = "application/json";
const SSE: &str = "text/event-stream";

/// Preserve the kind of an internal deadline without passing upstream error
/// strings through either SSE adapter. Do not turn partial output into EOF.
pub(super) fn stream_failure(cause: Option<&anyhow::Error>) -> axum::BoxError {
    if cause
        .and_then(|e| e.downcast_ref::<axum::Error>())
        .is_some_and(crate::proxy::is_idle_timeout)
    {
        return Box::new(crate::proxy::IdleTimeout);
    }
    Box::new(std::io::Error::other("AI stream interrupted"))
}

/// Deployment validation has already checked path syntax and model names.
/// Gemini is the only wire protocol where the model enters the URI.
pub(super) fn encode(
    target: &AiTarget,
    input: &Value,
    embeddings: bool,
    stream: bool,
) -> Result<(String, Vec<u8>)> {
    let provider = target.provider.as_str();
    ensure!(!embeddings || (!stream && provider == "openai"));
    let base = match target.base_path.as_str() {
        "" if provider == "gemini" => "/v1beta",
        "" => "/v1",
        "/" => "",
        path => path,
    };
    let model = target.model.as_str();
    let (uri, body) = match provider {
        "openai" => {
            let endpoint = if embeddings {
                "embeddings"
            } else {
                "chat/completions"
            };
            (format!("{base}/{endpoint}"), openai::request(input, model)?)
        }
        "anthropic" => (
            format!("{base}/messages"),
            anthropic::request(input, model, stream)?,
        ),
        "gemini" => {
            let endpoint = if stream {
                "streamGenerateContent?alt=sse"
            } else {
                "generateContent"
            };
            (
                format!("{base}/models/{model}:{endpoint}"),
                gemini::request(input, model, stream)?,
            )
        }
        _ => bail!("unknown provider"),
    };
    Ok((uri, serde_json::to_vec(&body)?))
}

pub(super) fn response_media(response: &Response, stream: bool) -> Result<&'static str> {
    let media = if stream { SSE } else { JSON };
    let headers = response.headers();
    let mut types = headers.get_all(CONTENT_TYPE).iter();
    ensure!(
        response.status().is_success()
            && types
                .next()
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.split(';').next())
                .is_some_and(|value| value.trim().eq_ignore_ascii_case(media))
            && types.next().is_none()
            && headers
                .get_all(CONTENT_ENCODING)
                .iter()
                .all(|value| value.as_bytes().eq_ignore_ascii_case(b"identity")),
        "unexpected provider response"
    );
    Ok(media)
}

pub(super) async fn decode(
    target: &AiTarget,
    response: Response,
    embeddings: bool,
    stream: bool,
) -> Result<Response> {
    let media = response_media(&response, stream)?;
    let body = response.into_body();
    let mut reported = None;
    let mut translated = None;
    let out = if stream {
        let slot = crate::llm::StreamUsage::default();
        translated = Some(slot.clone());
        sse::translate(body, target, slot)?
    } else {
        let bytes = timeout(TIMEOUT, to_bytes(body, JSON_LIMIT)).await??;
        ensure!(super::json_within_budget(&bytes, 262_144));
        let value: Value = serde_json::from_slice(&bytes)?;
        drop(bytes);
        ensure!(value.is_object() && value["error"].is_null());
        let alias = &target.alias;
        let mut result = match target.provider.as_str() {
            "openai" => openai::response(value, embeddings)?,
            "anthropic" => anthropic::response(value, alias)?,
            "gemini" => gemini::response(value, alias)?,
            _ => bail!("unknown provider"),
        };
        result["model"] = Value::String(alias.clone());
        if !embeddings {
            result["object"] = "chat.completion".into();
            if !result["id"].is_string() {
                result["id"] = completion_id().into();
            }
            if !result["created"].is_u64() {
                result["created"] = chrono::Utc::now().timestamp().into();
            }
        }
        // The embedding wire format omits completion_tokens. Infer zero
        // for accounting only, without changing the provider usage object.
        let usage = &result["usage"];
        if let (Some(input), Some(output)) = (
            usage["prompt_tokens"].as_u64(),
            usage["completion_tokens"]
                .as_u64()
                .or(embeddings.then_some(0)),
        ) {
            reported = Some(crate::llm::ReportedUsage(input, output));
        }
        Body::from(serde_json::to_vec(&result)?)
    };
    let mut reply = Response::builder()
        .header(CONTENT_TYPE, media)
        .header(CACHE_CONTROL, "no-store")
        .body(out)?;
    if let Some(slot) = translated {
        reply.extensions_mut().insert(slot);
    }
    if let Some(pair) = reported {
        reply.extensions_mut().insert(pair);
    }
    Ok(reply)
}

fn completion_id() -> String {
    format!("chatcmpl-{}", uuid::Uuid::new_v4().simple())
}

enum Event {
    Skip,
    Chunk(Value),
    Done,
}

fn chunk(delta: Value, finish: Option<&str>, usage: Option<Value>) -> Value {
    let mut value = json!({"choices":[{"index":0, "delta":delta, "finish_reason":finish}]});
    if let Some(usage) = usage {
        value["usage"] = usage;
    }
    value
}
