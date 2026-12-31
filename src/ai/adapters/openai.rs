//! Keep provider-specific inference parameters (including the ones used by
//! local inference servers), but don't forward SDK transport configuration.
use anyhow::{Result, ensure};
use serde_json::Value;

pub(super) fn request(input: &Value, model: &str) -> Result<Value> {
    let params = input
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("expected JSON object"))?;
    for name in params.keys() {
        ensure!(
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "api_key"
                    | "api_base"
                    | "base_url"
                    | "authorization"
                    | "headers"
                    | "extra_headers"
                    | "api_version"
                    | "default_headers"
                    | "auth"
                    | "credentials"
                    | "proxy"
            ),
            "unsupported transport parameter"
        );
    }
    let mut value = input.clone();
    value["model"] = model.into();
    Ok(value)
}

fn project(value: &mut Value, fields: &[&str]) -> Result<()> {
    let Some(map) = value.as_object_mut() else {
        anyhow::bail!("expected JSON object")
    };
    map.retain(|name, _| fields.contains(&name.as_str()));
    Ok(())
}

fn filter_usage(value: &mut Value) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    project(
        value,
        &[
            "prompt_tokens",
            "completion_tokens",
            "total_tokens",
            "prompt_tokens_details",
            "completion_tokens_details",
            "prompt_cache_hit_tokens",
            "prompt_cache_miss_tokens",
        ],
    )?;
    for field in ["prompt_tokens_details", "completion_tokens_details"] {
        if let Some(details) = value.get_mut(field).and_then(Value::as_object_mut) {
            details.retain(|_, count| count.is_u64());
        } else if !value[field].is_null() {
            anyhow::bail!("invalid usage detail")
        }
    }
    for field in [
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
        "prompt_cache_hit_tokens",
        "prompt_cache_miss_tokens",
    ] {
        ensure!(value[field].is_null() || value[field].is_u64());
    }
    Ok(())
}

pub(super) fn response(mut value: Value, embeddings: bool) -> Result<Value> {
    if embeddings {
        project(&mut value, &["data", "usage"])?;
        let Some(data) = value["data"].as_array_mut() else {
            anyhow::bail!("missing embeddings")
        };
        ensure!(!data.is_empty());
        for (index, item) in data.iter_mut().enumerate() {
            project(item, &["embedding", "index"])?;
            ensure!(
                item["embedding"].is_string()
                    || item["embedding"]
                        .as_array()
                        .is_some_and(|v| !v.is_empty() && v.iter().all(Value::is_number))
            );
            item["object"] = "embedding".into();
            if !item["index"].is_u64() {
                item["index"] = index.into();
            }
        }
        value["object"] = "list".into();
        if let Some(usage) = value.get_mut("usage") {
            filter_usage(usage)?;
        }
    } else {
        filter_chat(&mut value, false)?;
    }
    Ok(value)
}

pub(super) fn filter_chat(value: &mut Value, stream: bool) -> Result<()> {
    ensure!(value["error"].is_null());
    project(
        value,
        &[
            "id",
            "created",
            "choices",
            "system_fingerprint",
            "service_tier",
            "usage",
        ],
    )?;
    if let Some(usage) = value.get_mut("usage") {
        filter_usage(usage)?;
    }
    let has_usage = value["usage"].is_object();
    let Some(choices) = value["choices"].as_array_mut() else {
        anyhow::bail!("missing choices")
    };
    ensure!(!choices.is_empty() || (stream && has_usage));
    let field = if stream { "delta" } else { "message" };
    for (index, choice) in choices.iter_mut().enumerate() {
        project(choice, &["index", "finish_reason", "logprobs", field])?;
        if !choice["index"].is_u64() {
            choice["index"] = index.into();
        }
        // A few compatible servers omit the empty delta on a stop chunk.
        if stream && choice[field].is_null() && choice["finish_reason"].is_string() {
            choice[field] = serde_json::json!({});
        }
        let output = &mut choice[field];
        project(
            output,
            &[
                "role",
                "content",
                "refusal",
                "tool_calls",
                "function_call",
                "audio",
                "annotations",
                "reasoning_content",
                "reasoning",
                "reasoning_details",
            ],
        )?;
        if !stream && !output["role"].is_string() {
            output["role"] = "assistant".into();
        }
    }
    Ok(())
}
