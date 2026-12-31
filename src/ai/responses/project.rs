//! Project provider responses into a stateless local representation.
use super::Output;
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};

impl Output {
    pub(super) fn part(part: &Value) -> Result<Value> {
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

    pub(super) fn item(&self, item: &Value, index: u64, status: &str) -> Result<Value> {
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

    pub(super) fn project(&self, value: &Value, status: &str) -> Result<Value> {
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
