//! Project provider responses into a stateless local representation.
use super::{Output, tools};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};

// Borrow from one provider item at a time. The SSE decoder retains only
// the small identifiers, the function name and a digest of the arguments.
pub(super) struct Function<'a> {
    pub index: u64,
    pub id: &'a str,
    pub call_id: &'a str,
    pub name: &'a str,
    pub arguments: &'a str,
    complete: bool,
}

fn handle(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| s.len() <= 128 && !s.trim().is_empty() && !s.contains(char::is_control))
        .ok_or_else(|| anyhow::anyhow!("invalid function handle"))
}

impl Function<'_> {
    // Streamed completion has already checked the JSON at arguments.done.
    // Parse nested JSON here only for a standalone provider document or
    // an incomplete stream that never received that event.
    pub(super) fn validate_arguments(&self) -> Result<()> {
        ensure!(!self.complete || tools::valid_arguments(self.arguments));
        Ok(())
    }

    pub(super) fn local(&self, output: &Output, status: &str) -> Value {
        json!({
            "type":"function_call", "id":output.function_id(self.index),
            "call_id":output.call_id(self.index), "status":status,
            "name":self.name, "arguments":self.arguments
        })
    }
}

fn refused(item: &Value) -> bool {
    item["content"].as_array().is_some_and(|parts| {
        parts.iter().any(|part| {
            part["type"] == "refusal"
                && part["refusal"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
        })
    })
}

impl Output {
    pub(super) fn function<'a>(
        &self,
        item: &'a Value,
        index: u64,
        status: &str,
    ) -> Result<Function<'a>> {
        ensure!(item["type"] == "function_call" && item["error"].is_null());
        let name = item["name"]
            .as_str()
            .filter(|n| self.tools.as_ref().is_some_and(|t| t.allows(n)))
            .ok_or_else(|| anyhow::anyhow!("unexpected function"))?;
        let arguments = item["arguments"]
            .as_str()
            .filter(|s| s.len() <= tools::ARGUMENT_LIMIT)
            .ok_or_else(|| anyhow::anyhow!("invalid function arguments"))?;
        if let Some(stage) = item.get("status") {
            ensure!(
                stage == status
                    || (status == "incomplete"
                        && matches!(stage.as_str(), Some("in_progress" | "completed")))
            );
        }
        ensure!(status != "in_progress" || arguments.is_empty());
        Ok(Function {
            index,
            id: handle(&item["id"])?,
            call_id: handle(&item["call_id"])?,
            name,
            arguments,
            complete: status == "completed" || item["status"] == "completed",
        })
    }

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
        self.snapshot(value, status, |function| {
            if let Some(call) = function {
                call.validate_arguments()?;
            }
            Ok(())
        })
    }

    pub(super) fn snapshot(
        &self,
        value: &Value,
        status: &str,
        check: impl FnOnce(Option<Function<'_>>) -> Result<()>,
    ) -> Result<Value> {
        ensure!(
            value.is_object()
                && value["object"] == "response"
                && value["error"].is_null()
                && value["status"] == status
        );
        let items = value["output"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("missing response output"))?;
        let mut output = Vec::with_capacity(items.len());
        let mut function = None;
        for (i, item) in items.iter().enumerate() {
            let index = i as u64;
            if item["type"] == "function_call" {
                ensure!(function.is_none() && status != "in_progress");
                let call = self.function(item, index, status)?;
                output.push(call.local(self, status));
                function = Some(call);
            } else {
                output.push(self.item(item, index, status)?);
            }
        }
        if status == "completed"
            && function.is_none()
            && self.tools.as_ref().is_some_and(|t| t.required())
        {
            ensure!(output.iter().any(refused), "provider omitted required call");
        }
        check(function)?;
        let mut result = json!({
            "id":self.id, "object":"response", "created_at":self.created,
            "model":self.alias,"status":status,"error":null,"store":false,"background":false,
            "usage":null, "incomplete_details":null,
            "instructions":null,"metadata":{},"tools":[],"tool_choice":"none","parallel_tool_calls":false
        });
        result["output"] = Value::Array(output);
        if let Some(tools) = &self.tools {
            tools.populate(&mut result);
        }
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
