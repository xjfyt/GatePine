//! Translate Chat Completions to Messages. Only visible text and client tool
//! calls cross the response boundary. Thinking and signatures stay upstream.
use super::{Event, chunk};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::HashSet;

fn string(value: &Value) -> Result<&str> {
    value.as_str().context("expected a string")
}

fn only(value: &Value, names: &[&str]) -> Result<()> {
    ensure!(
        value.as_object().is_some_and(|m| m
            .iter()
            .all(|(k, v)| v.is_null() || names.contains(&k.as_str()))),
        "unsupported parameter"
    );
    Ok(())
}

fn image(item: &Value) -> Result<Value> {
    only(item, &["url", "detail"])?;
    ensure!(item["detail"].is_null() || item["detail"] == "auto");
    let url = string(&item["url"])?;
    let source = if let Some(data) = url.strip_prefix("data:") {
        let (media, payload) = data.split_once(";base64,").context("missing base64 data")?;
        ensure!(
            matches!(
                media,
                "image/jpeg" | "image/png" | "image/gif" | "image/webp"
            ) && !payload.is_empty()
        );
        json!({"type":"base64", "media_type":media, "data":payload})
    } else {
        ensure!(url.starts_with("https://") && url::Url::parse(url).is_ok());
        json!({"type":"url","url":url})
    };
    Ok(json!({"type":"image","source":source}))
}

fn blocks(content: &Value, allow_image: bool) -> Result<Vec<Value>> {
    if let Some(s) = content.as_str() {
        return Ok(vec![json!({"type":"text","text":s})]);
    }
    let parts = content.as_array().context("missing content")?;
    ensure!(!parts.is_empty());
    parts
        .iter()
        .map(|item| match string(&item["type"])? {
            "text" => {
                only(item, &["type", "text"])?;
                Ok(json!({"type":"text", "text":string(&item["text"])?}))
            }
            "image_url" if allow_image => {
                only(item, &["type", "image_url"])?;
                image(&item["image_url"])
            }
            _ => bail!("unsupported content block"),
        })
        .collect()
}

fn messages(input: &Value, out: &mut Value) -> Result<()> {
    let mut system = Vec::new();
    let mut list: Vec<Value> = Vec::new();
    let mut pending = HashSet::new();
    let mut results = Vec::new();
    let mut budget = 512 * 1024;
    for msg in input.as_array().context("missing messages")? {
        only(msg, &["role", "content", "tool_calls", "tool_call_id"])?;
        let role = string(&msg["role"])?;
        let content = &msg["content"];
        ensure!(role == "assistant" || msg["tool_calls"].is_null());
        ensure!(role == "tool" || msg["tool_call_id"].is_null());
        if role == "tool" {
            let id = string(&msg["tool_call_id"])?;
            ensure!(pending.remove(id));
            let data = if content.is_string() {
                content.clone()
            } else {
                Value::Array(blocks(content, true)?)
            };
            results.push(json!({"type":"tool_result","tool_use_id":id,"content":data}));
            if pending.is_empty() {
                list.push(json!({"role":"user","content":std::mem::take(&mut results)}));
            }
            continue;
        }
        ensure!(pending.is_empty());
        if matches!(role, "system" | "developer") {
            ensure!(list.is_empty(), "system message must precede conversation");
            system.extend(blocks(content, false)?);
            continue;
        }
        ensure!(matches!(role, "user" | "assistant"));
        if msg["tool_calls"].is_null() && content.is_string() {
            list.push(json!({"role":role,"content":content}));
            continue;
        }
        let mut parts = if content.is_null() {
            Vec::new()
        } else {
            blocks(content, role == "user")?
        };
        if !msg["tool_calls"].is_null() {
            for call in msg["tool_calls"].as_array().context("invalid tool calls")? {
                only(call, &["id", "type", "function"])?;
                ensure!(call["type"] == "function");
                let id = string(&call["id"])?;
                ensure!(!id.is_empty() && pending.insert(id));
                let function = &call["function"];
                only(function, &["name", "arguments"])?;
                let args = string(&function["arguments"])?;
                ensure!(
                    args.len() <= budget && crate::ai::json_within_budget(args.as_bytes(), 8192)
                );
                budget -= args.len();
                let parsed: Value = serde_json::from_str(args)?;
                ensure!(parsed.is_object());
                parts.push(json!({"type":"tool_use", "id":id, "name":string(&function["name"])?, "input":parsed}));
            }
        }
        ensure!(!parts.is_empty());
        list.push(json!({"role":role,"content":parts}));
    }
    ensure!(pending.is_empty() && !list.is_empty());
    if system.len() == 1 {
        out["system"] = system[0]["text"].take();
    } else if !system.is_empty() {
        out["system"] = Value::Array(system);
    }
    out["messages"] = Value::Array(list);
    Ok(())
}

fn tools(input: &Value, out: &mut Value) -> Result<()> {
    let mut names = HashSet::new();
    let mut mapped = Vec::new();
    if !input["tools"].is_null() {
        for tool in input["tools"].as_array().context("invalid tools")? {
            only(tool, &["type", "function"])?;
            ensure!(tool["type"] == "function");
            let f = &tool["function"];
            only(f, &["name", "description", "parameters", "strict"])?;
            let name = string(&f["name"])?;
            ensure!(!name.is_empty() && names.insert(name));
            let mut entry = json!({"name":name,"input_schema":{"type":"object","properties":{}}});
            if !f["parameters"].is_null() {
                ensure!(f["parameters"]["type"] == "object");
                entry["input_schema"] = f["parameters"].clone();
            }
            for field in ["description", "strict"] {
                if !f[field].is_null() {
                    entry[field] = f[field].clone();
                }
            }
            mapped.push(entry);
        }
    }
    let c = &input["tool_choice"];
    if mapped.is_empty() {
        ensure!(c.is_null() || c == "none" || c == "auto");
        return Ok(());
    }
    let mut choice = match c.as_str() {
        Some("auto" | "none") => json!({"type":c}),
        Some("required") => json!({"type":"any"}),
        None if c.is_null() => json!({"type":"auto"}),
        None if c["type"] == "function" => {
            only(c, &["type", "function"])?;
            only(&c["function"], &["name"])?;
            let name = string(&c["function"]["name"])?;
            ensure!(names.contains(name));
            json!({"type":"tool","name":name})
        }
        _ => bail!("unsupported tool choice"),
    };
    if !input["parallel_tool_calls"].is_null() && c != "none" {
        choice["disable_parallel_tool_use"] = json!(
            !input["parallel_tool_calls"]
                .as_bool()
                .context("expected boolean")?
        );
    }
    out["tools"] = Value::Array(mapped);
    out["tool_choice"] = choice;
    Ok(())
}

pub(super) fn request(input: &Value, model: &str, stream: bool) -> Result<Value> {
    only(
        input,
        &[
            "model",
            "messages",
            "stream",
            "stream_options",
            "n",
            "temperature",
            "top_p",
            "max_tokens",
            "max_completion_tokens",
            "stop",
            "tools",
            "tool_choice",
            "parallel_tool_calls",
            "response_format",
        ],
    )?;
    ensure!(input["n"].is_null() || input["n"] == 1);
    if !input["stream_options"].is_null() {
        only(&input["stream_options"], &["include_usage"])?;
        ensure!(stream && input["stream_options"]["include_usage"].is_boolean());
    }
    let max_tokens = match (&input["max_tokens"], &input["max_completion_tokens"]) {
        (Value::Null, Value::Null) => 4096,
        (v, Value::Null) | (Value::Null, v) => v.as_u64().context("invalid token limit")?,
        _ => bail!("conflicting token limits"),
    };
    ensure!(max_tokens > 0);
    let mut out = json!({"model":model,"max_tokens":max_tokens,"stream":stream});
    let format = &input["response_format"];
    if !format.is_null() && format != &json!({"type":"text"}) {
        only(format, &["type", "json_schema"])?;
        let spec = &format["json_schema"];
        only(spec, &["name", "description", "strict", "schema"])?;
        ensure!(format["type"] == "json_schema" && spec["schema"].is_object());
        ensure!(spec["name"].is_string() && (spec["strict"].is_null() || spec["strict"] == true));
        let mut schema = spec["schema"].clone();
        if !spec["description"].is_null() {
            ensure!(spec["description"].is_string() && schema["description"].is_null());
            schema["description"] = spec["description"].clone();
        }
        out["output_config"] = json!({"format":{"type":"json_schema","schema":schema}});
    }
    messages(&input["messages"], &mut out)?;
    tools(input, &mut out)?;
    for key in ["temperature", "top_p"] {
        if !input[key].is_null() {
            ensure!(
                input[key]
                    .as_f64()
                    .is_some_and(|x| (0.0..=1.0).contains(&x))
            );
            out[key] = input[key].clone();
        }
    }
    match &input["stop"] {
        Value::Null => (),
        Value::String(s) if !s.is_empty() => out["stop_sequences"] = json!([s]),
        Value::Array(items) if items.iter().all(Value::is_string) => {
            out["stop_sequences"] = input["stop"].clone()
        }
        _ => bail!("invalid stop sequences"),
    }
    Ok(out)
}

fn finish(stop: &Value) -> Result<&'static str> {
    Ok(match string(stop)? {
        "end_turn" | "stop_sequence" => "stop",
        "max_tokens" | "model_context_window_exceeded" => "length",
        "tool_use" => "tool_calls",
        "refusal" => "content_filter",
        _ => bail!("unsupported stop reason"),
    })
}

// Anthropic counts cache writes and reads separately from uncached input.
fn prompt(usage: &Value) -> Option<u64> {
    usage["input_tokens"]
        .as_u64()?
        .checked_add(usage["cache_creation_input_tokens"].as_u64().unwrap_or(0))?
        .checked_add(usage["cache_read_input_tokens"].as_u64().unwrap_or(0))
}

fn counts(usage: &Value) -> Option<Value> {
    totals(prompt(usage)?, usage["output_tokens"].as_u64()?)
}

fn totals(prompt: u64, output: u64) -> Option<Value> {
    Some(
        json!({"prompt_tokens":prompt,"completion_tokens":output,"total_tokens":prompt.checked_add(output)?}),
    )
}

fn tool_call(block: &Value, args: &str) -> Result<Value> {
    Ok(
        json!({"id":string(&block["id"])?, "type":"function", "function":{"name":string(&block["name"])?, "arguments":args}}),
    )
}

pub(super) fn response(input: Value, alias: &str) -> Result<Value> {
    ensure!(input["error"].is_null() && (input["role"].is_null() || input["role"] == "assistant"));
    let mut text = String::new();
    let mut calls = Vec::new();
    for block in input["content"].as_array().context("missing content")? {
        match string(&block["type"])? {
            "text" => text.push_str(string(&block["text"])?),
            "tool_use" => {
                ensure!(block["input"].is_object());
                calls.push(tool_call(block, &serde_json::to_string(&block["input"])?)?);
            }
            "thinking" | "redacted_thinking" => (),
            _ => bail!("unsupported output block"),
        }
    }
    let mut msg = json!({"role":"assistant","content":text});
    if !calls.is_empty() {
        msg["tool_calls"] = Value::Array(calls);
        if text.is_empty() {
            msg["content"] = Value::Null;
        }
    }
    let reason = finish(&input["stop_reason"])?;
    let mut out = json!({
        "id":input["id"].as_str(),
        "created": chrono::Utc::now().timestamp(),
        "object":"chat.completion","model":alias,
        "choices":[{"index":0,"message":msg,"finish_reason":reason}]
    });
    if let Some(usage) = counts(&input["usage"]) {
        out["usage"] = usage;
    }
    Ok(out)
}

enum Block {
    Text,
    Tool(bool),
    Hidden,
}

#[derive(Default)]
struct Summary {
    reason: Option<&'static str>,
    output: Option<u64>,
}

#[derive(Default)]
pub(super) struct Stream {
    started: bool,
    finished: bool,
    block: Option<Block>,
    index: u64,
    tools: u64,
    prompt: Option<u64>,
    summary: Option<Summary>,
}

impl Stream {
    // An empty tool call gets a synthetic "{}" after the block closes.
    // Only mark actual provider data as the first content sample.
    pub(super) fn in_block(&self) -> bool {
        self.block.is_some()
    }

    pub(super) fn finished(&self) -> bool {
        self.finished
    }

    pub(super) fn event(&mut self, input: Value) -> Result<Event> {
        let tag = string(&input["type"])?;
        if tag == "ping" {
            return Ok(Event::Skip);
        }
        ensure!(input["error"].is_null());
        if tag == "message_start" {
            ensure!(!self.started && !self.finished && input["message"].is_object());
            self.started = true;
            self.prompt = prompt(&input["message"]["usage"]);
            return Ok(Event::Chunk(chunk(json!({"role":"assistant"}), None, None)));
        }
        ensure!(self.started);
        if tag == "message_delta" {
            ensure!(self.block.is_none());
            // A stream may send more than one cumulative update. Delay only
            // the finish chunk, never buffer the content or tool arguments.
            ensure!(
                input["delta"].is_object()
                    || (input["delta"].is_null() && input["usage"].is_object())
            );
            let summary = self.summary.get_or_insert_default();
            let reason = &input["delta"]["stop_reason"];
            if !reason.is_null() {
                let reason = finish(reason)?;
                ensure!(summary.reason.is_none_or(|prev| prev == reason));
                summary.reason = Some(reason);
            }
            let usage = &input["usage"];
            self.prompt = self.prompt.or_else(|| prompt(usage));
            if let Some(output) = usage["output_tokens"].as_u64() {
                summary.output = Some(output);
            }
            return Ok(Event::Skip);
        }
        if tag == "message_stop" {
            let summary = self.summary.take().context("missing message delta")?;
            let reason = summary.reason.context("missing stop reason")?;
            self.started = false;
            self.finished = true;
            let usage = self
                .prompt
                .zip(summary.output)
                .and_then(|(input, output)| totals(input, output));
            return Ok(Event::Chunk(chunk(json!({}), Some(reason), usage)));
        }
        ensure!(self.summary.is_none());
        ensure!(input["index"].as_u64() == Some(self.index));
        let data = match tag {
            "content_block_start" if self.block.is_none() => self.start(&input["content_block"])?,
            "content_block_delta" => self.delta(&input["delta"])?,
            "content_block_stop" => {
                let block = self.block.take().context("no matching block")?;
                self.index += 1;
                if matches!(block, Block::Tool(false)) {
                    self.args("{}")
                } else {
                    return Ok(Event::Skip);
                }
            }
            _ => bail!("invalid event"),
        };
        if data.is_null() {
            Ok(Event::Skip)
        } else {
            Ok(Event::Chunk(chunk(data, None, None)))
        }
    }

    fn start(&mut self, block: &Value) -> Result<Value> {
        match string(&block["type"])? {
            "text" => {
                self.block = Some(Block::Text);
                let s = string(&block["text"])?;
                if s.is_empty() {
                    Ok(Value::Null)
                } else {
                    Ok(json!({"content":s}))
                }
            }
            "tool_use" => {
                ensure!(block["input"].as_object().is_some_and(|obj| obj.is_empty()));
                let mut call = tool_call(block, "")?;
                self.block = Some(Block::Tool(false));
                call["index"] = json!(self.tools);
                self.tools += 1;
                Ok(json!({"tool_calls":[call]}))
            }
            "thinking" | "redacted_thinking" => {
                self.block = Some(Block::Hidden);
                Ok(Value::Null)
            }
            _ => bail!("unsupported output block"),
        }
    }
    fn args(&self, s: &str) -> Value {
        json!({"tool_calls":[{"index":self.tools-1,"function":{"arguments":s}}]})
    }
    fn delta(&mut self, delta: &Value) -> Result<Value> {
        match (&mut self.block, string(&delta["type"])?) {
            (Some(Block::Text), "text_delta") => Ok(json!({"content":string(&delta["text"])?})),
            (Some(Block::Tool(seen)), "input_json_delta") => {
                let s = string(&delta["partial_json"])?;
                *seen |= !s.is_empty();
                Ok(self.args(s))
            }
            (Some(Block::Hidden), "thinking_delta" | "signature_delta") => Ok(Value::Null),
            _ => bail!("unsupported content delta"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_image_tools_and_grouped_results() {
        let input = json!({
            "model":"public", "messages":[
                {"role":"system","content":"brief"},
                {"role":"user","content":[{"type":"text","text":"describe"},
                    {"type":"image_url","image_url":{"url":"data:image/png;base64,eA=="}}]},
                {"role":"assistant","content":null,"tool_calls":[
                    {"type":"function","id":"a","function":{"name":"explain","arguments":"{\"id\":1}"}},
                    {"type":"function","id":"b","function":{"name":"explain","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"a","content":"first"},
                {"role":"tool","tool_call_id":"b","content":"second"}
            ],
            "max_completion_tokens":30,"stop":"\n","temperature":0.3,
            "tools":[{"type":"function","function":{"name":"explain","parameters":{"type":"object"}}}],
            "tool_choice":{"type":"function","function":{"name":"explain"}},"parallel_tool_calls":false
        });
        let wire = request(&input, "real", true).unwrap();
        assert_eq!(wire["system"], "brief");
        assert_eq!(wire["model"], "real");
        assert_eq!(wire["max_tokens"], 30);
        assert_eq!(wire["stop_sequences"], json!(["\n"]));
        assert_eq!(
            wire["messages"][0]["content"][1]["source"]["media_type"],
            "image/png"
        );
        assert_eq!(wire["messages"][1]["content"][0]["input"]["id"], 1);
        assert_eq!(wire["messages"][2]["content"][1]["tool_use_id"], "b");
        assert_eq!(
            wire["tool_choice"],
            json!({"type":"tool","name":"explain","disable_parallel_tool_use":true})
        );
        assert_eq!(wire["tools"][0]["input_schema"]["type"], "object");
    }

    #[test]
    fn strict_response_schema_preserves_constraints() {
        let input = json!({
            "messages":[{"role":"user","content":"Is the service online?"}],
            "response_format":{"type":"json_schema","json_schema":{
                "name":"result", "description":"Health check", "strict":true,
                "schema":{"type":"object","properties":{"ok":{"type":"boolean"}},
                    "required":["ok"],"additionalProperties":false}
            }}
        });
        let wire = request(&input, "deployment", false).unwrap();
        let format = &wire["output_config"]["format"];
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["schema"]["description"], "Health check");
        assert_eq!(format["schema"]["additionalProperties"], false);
        assert_eq!(format["schema"]["required"], json!(["ok"]));
    }

    #[test]
    fn incompatible_requests_fail_closed() {
        let base = json!({"messages":[{"role":"user","content":"hello"}]});
        assert_eq!(request(&base, "model", false).unwrap()["max_tokens"], 4096);
        for (key, value) in [
            ("api_key", json!("bogus")),
            ("temperature", json!(1.5)),
            ("response_format", json!({"type":"json_object"})),
            (
                "messages",
                json!([{"role":"tool","content":"data","tool_call_id":"missing"}]),
            ),
            (
                "messages",
                json!([{"role":"user","content":[{"type":"input_audio"}]}]),
            ),
            (
                "messages",
                json!([{"role":"user","content":"a"},{"role":"system","content":"b"}]),
            ),
        ] {
            let mut input = base.clone();
            input[key] = value;
            assert!(request(&input, "model", false).is_err());
        }
    }

    #[test]
    fn responses_hide_thinking_and_include_cache() {
        let answer=response(json!({
            "id":"msg_1","model":"private","stop_reason":"tool_use",
            "content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"ready"},
                {"type":"tool_use","id":"t","name":"lookup","input":{"x":1}}],
            "usage":{"input_tokens":4,"output_tokens":1,"cache_read_input_tokens":3,"cache_creation_input_tokens":2}
        }),"public").unwrap();
        let choice = &answer["choices"][0];
        assert_eq!(choice["message"]["content"], "ready");
        assert_eq!(choice["finish_reason"], "tool_calls");
        assert_eq!(
            choice["message"]["tool_calls"][0]["function"]["arguments"],
            "{\"x\":1}"
        );
        assert_eq!(answer["usage"]["total_tokens"], 10);
        assert!(!answer.to_string().contains("private"));
        assert!(counts(&json!({"input_tokens":u64::MAX,"output_tokens":2})).is_none());
    }

    fn part(event: Event) -> Value {
        let Event::Chunk(v) = event else {
            panic!("expected stream chunk")
        };
        v
    }

    #[test]
    fn streaming_tool_uses_separate_indices_and_cumulative_usage() {
        let mut s = Stream::default();
        for v in [
            json!({"type":"message_start","message":{"usage":{"input_tokens":4,"output_tokens":1}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"Hi"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"ping"}),
        ] {
            s.event(v).unwrap();
        }
        let start=part(s.event(json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","name":"lookup","id":"a","input":{}}})).unwrap());
        assert_eq!(start["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
        for arg in ["{", "}"] {
            let piece=part(s.event(json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":arg}})).unwrap());
            assert_eq!(
                piece["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
                arg
            );
        }
        assert!(matches!(
            s.event(json!({"type":"content_block_stop","index":1})),
            Ok(Event::Skip)
        ));
        for event in [
            json!({"type":"message_delta","delta":{"stop_reason":null},"usage":{"output_tokens":1}}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}),
            json!({"type":"ping"}),
            json!({"type":"message_delta","delta":{},"usage":{"output_tokens":3}}),
        ] {
            assert!(matches!(s.event(event), Ok(Event::Skip)));
            assert!(!s.finished());
        }
        let end = part(s.event(json!({"type":"message_stop"})).unwrap());
        assert_eq!(end["usage"]["total_tokens"], 7);
        assert_eq!(end["choices"][0]["finish_reason"], "tool_calls");
        assert!(s.finished());
        assert!(s.event(json!({"type":"message_stop"})).is_err());
    }

    #[test]
    fn message_delta_requires_a_consistent_stop_reason_and_closed_content() {
        let mut s = Stream::default();
        s.event(json!({"type":"message_start","message":{}}))
            .unwrap();
        s.event(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})).unwrap();
        let end = json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}});
        assert!(s.event(end.clone()).is_err());
        s.event(json!({"type":"content_block_stop","index":0}))
            .unwrap();
        s.event(end).unwrap();
        assert!(
            s.event(json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}}))
                .is_err()
        );
        assert!(s.event(json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":"late"}})).is_err());
        let mut incomplete = Stream::default();
        incomplete
            .event(json!({"type":"message_start","message":{}}))
            .unwrap();
        incomplete
            .event(json!({"type":"message_delta","delta":{},"usage":{"output_tokens":8}}))
            .unwrap();
        assert!(incomplete.event(json!({"type":"message_stop"})).is_err());
    }

    #[test]
    fn rejects_disordered_streams_and_upstream_errors() {
        let mut s = Stream::default();
        assert!(s.event(json!({"type":"message_stop"})).is_err());
        s.event(json!({"type":"message_start","message":{}}))
            .unwrap();
        assert!(s.event(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"x"}})).is_err());
        assert!(s.event(json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}})).is_err());
        assert!(
            s.event(json!({"type":"error","error":{"message":"private"}}))
                .is_err()
        );
    }
}
