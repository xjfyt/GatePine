//! Responses has named SSE events and a terminal response object, unlike
//! Chat's [DONE] marker. Reuse the same bounded line and data parser.
mod call;

use super::{Output, TIMEOUT};
use crate::ai::adapters::sse::{OutputBuffer, Parser};
use anyhow::{Result, bail, ensure};
use axum::body::{Body, BodyDataStream, Bytes};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use tokio::time::timeout;

struct Decoder {
    body: BodyDataStream,
    pending: Bytes,
    parser: Parser,
    output: Output,
    sequence: u64,
    content: bool,
    usage: crate::llm::StreamUsage,
    calls: call::Calls,
}

fn index(value: &Value, name: &str) -> Result<u64> {
    match value.get(name) {
        None => Ok(0),
        Some(v) => v
            .as_u64()
            .filter(|n| *n <= u32::MAX as u64)
            .ok_or_else(|| anyhow::anyhow!("invalid event index")),
    }
}

impl Decoder {
    fn event(&mut self, mut value: Value, buffer: OutputBuffer) -> Result<(Bytes, bool)> {
        ensure!(value["error"].is_null());
        let Some(Value::String(tag)) = value.get_mut("type").map(Value::take) else {
            bail!("missing event type")
        };
        let kind = tag.as_str();
        let mut out = json!({"type":kind,"sequence_number":self.sequence});
        self.sequence += 1;
        let mut done = false;
        match kind {
            "response.created"
            | "response.in_progress"
            | "response.completed"
            | "response.incomplete" => {
                let status = match kind {
                    "response.completed" => "completed",
                    "response.incomplete" => "incomplete",
                    _ => "in_progress",
                };
                done = status != "in_progress";
                let response = &value["response"];
                out["response"] = self.output.snapshot(response, status, |function| {
                    self.calls.snapshot(response, status, function)
                })?;
            }
            "response.output_item.added" | "response.output_item.done" => {
                let i = index(&value, "output_index")?;
                let status = if kind.ends_with(".added") {
                    "in_progress"
                } else {
                    "completed"
                };
                out["output_index"] = i.into();
                let item = &value["item"];
                out["item"] = if item["type"] == "function_call" {
                    ensure!(value.get("output_index").is_some());
                    let function = self.output.function(item, i, status)?;
                    self.calls.item(&function, status)?;
                    function.local(&self.output, status)
                } else {
                    if self.output.tools.is_some() {
                        self.calls.other(i, &item["id"])?;
                    }
                    self.output.item(item, i, status)?
                };
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                ensure!(value.get("output_index").is_some());
                let i = index(&value, "output_index")?;
                self.calls
                    .arguments(i, &mut value, &mut out, kind.ends_with(".done"))?;
                out["output_index"] = i.into();
                out["item_id"] = self.output.function_id(i).into();
            }
            "response.content_part.added"
            | "response.content_part.done"
            | "response.output_text.delta"
            | "response.output_text.done"
            | "response.refusal.delta"
            | "response.refusal.done" => {
                let i = index(&value, "output_index")?;
                if self.output.tools.is_some() {
                    self.calls.other(i, &value["item_id"])?;
                }
                out["output_index"] = i.into();
                out["content_index"] = index(&value, "content_index")?.into();
                out["item_id"] = self.output.item_id(i).into();
                if kind.starts_with("response.content_part.") {
                    out["part"] = Output::part(&value["part"])?;
                } else {
                    let field = if kind.ends_with(".delta") {
                        "delta"
                    } else if kind.ends_with("text.done") {
                        "text"
                    } else {
                        "refusal"
                    };
                    ensure!(value[field].is_string());
                    out[field] = value[field].take();
                    if kind.starts_with("response.output_text.") {
                        out["logprobs"] = json!([]);
                    }
                }
            }
            _ => bail!("unsupported response event"),
        }
        let frame = buffer.encode(Some(kind), &out, &self.output.alias)?;
        if !self.content
            && matches!(
                kind,
                "response.output_text.delta" | "response.function_call_arguments.delta"
            )
            && out["delta"].as_str().is_some_and(|s| !s.is_empty())
        {
            self.usage.mark_content();
            self.content = true;
        }
        if done {
            let usage = &out["response"]["usage"];
            if let (Some(input), Some(output)) = (
                usage["input_tokens"].as_u64(),
                usage["output_tokens"].as_u64(),
            ) {
                self.usage.finish(crate::llm::ReportedUsage(input, output));
            }
        }
        Ok((frame, done))
    }

    async fn next(&mut self) -> Result<(Bytes, bool)> {
        loop {
            if self.pending.is_empty() {
                let Some(frame) = self.body.next().await else {
                    bail!("incomplete response stream")
                };
                self.pending = frame?;
                tokio::task::consume_budget().await;
            }
            if let Some((value, buffer)) = self.parser.read(&mut self.pending, |bytes| {
                ensure!(crate::ai::json_within_budget(bytes, 16_384));
                Ok(serde_json::from_slice(bytes)?)
            })? {
                return self.event(value, buffer);
            }
        }
    }
}

pub(super) fn translate(body: Body, output: Output, usage: crate::llm::StreamUsage) -> Body {
    let decoder = Decoder {
        body: body.into_data_stream(),
        pending: Bytes::new(),
        parser: Parser::default(),
        output,
        sequence: 0,
        content: false,
        usage,
        calls: call::Calls::default(),
    };
    Body::from_stream(stream::try_unfold(Some(decoder), |state| async move {
        let Some(mut decoder) = state else {
            return Ok(None);
        };
        match timeout(TIMEOUT, decoder.next()).await {
            Ok(Ok((bytes, done))) => Ok(Some((bytes, (!done).then_some(decoder)))),
            Ok(Err(cause)) => Err(crate::ai::adapters::stream_failure(Some(&cause))),
            Err(_) => Err(crate::ai::adapters::stream_failure(None)),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn projected_frames_are_independent_across_large_and_empty_text_deltas() {
        let big = "x".repeat(248 * 1024);
        let mut upstream = String::new();
        for (delta, private) in [(big.as_str(), 1), ("", 40 * 1024), ("松🌲", 1)] {
            let input = json!({
                "type":"response.output_text.delta", "delta":delta,
                "private":"hidden".repeat(private),
            });
            upstream.push_str(&format!("data: {input}\n\n"));
        }
        upstream.push_str("data: {\"type\":\"response.completed\",\"response\":{\"object\":\"response\",\"status\":\"completed\",\"output\":[]}}\n\n");
        let output = Output {
            alias: "alias".into(),
            id: "resp_local".into(),
            created: 10,
            tools: None,
        };
        let mut stream =
            translate(Body::from(upstream), output, Default::default()).into_data_stream();
        // Keep each frame alive until the source and decoder have been dropped.
        let mut frames = Vec::new();
        while let Some(frame) = stream.next().await {
            frames.push(frame.unwrap());
        }
        drop(stream);
        assert_eq!(frames.len(), 4);
        for (index, text) in [big.as_str(), "", "松🌲"].into_iter().enumerate() {
            let bytes = frames[index]
                .strip_prefix(b"event: response.output_text.delta\ndata: ")
                .unwrap()
                .strip_suffix(b"\n\n")
                .unwrap();
            let event: Value = serde_json::from_slice(bytes).unwrap();
            assert_eq!(event["sequence_number"], index);
            assert_eq!(event["delta"], text);
            assert!(event.get("private").is_none());
        }
        assert!(frames[1].len() < 512);
        assert!(frames[3].starts_with(b"event: response.completed\ndata: "));
    }
}
