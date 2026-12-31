//! Translate one Chat Completions candidate to/from Gemini generateContent.
//! The same state machine handles a full candidate and successive SSE deltas.
use super::{Event, chunk};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::HashMap;

fn string(v: &Value) -> Result<&str> {
    v.as_str().context("expected string")
}

fn only(v: &Value, names: &[&str]) -> Result<()> {
    ensure!(
        v.as_object().is_some_and(|o| o
            .iter()
            .all(|(k, v)| v.is_null() || names.contains(&k.as_str()))),
        "unsupported field"
    );
    Ok(())
}

fn parts(content: &Value, media: bool) -> Result<Vec<Value>> {
    if let Some(s) = content.as_str() {
        return Ok(vec![json!({"text":s})]);
    }
    let blocks = content.as_array().context("invalid content")?;
    ensure!(!blocks.is_empty());
    blocks
        .iter()
        .map(|part| {
            let kind = string(&part["type"])?;
            only(part, &["type", kind])?;
            let body = &part[kind];
            let (mime, data) = match kind {
                "text" => return Ok(json!({"text":string(body)?})),
                "image_url" if media => {
                    only(body, &["url", "detail"])?;
                    ensure!(body["detail"].is_null() || body["detail"] == "auto");
                    let (mime, data) = string(&body["url"])?
                        .strip_prefix("data:")
                        .and_then(|s| s.split_once(";base64,"))
                        .context("inline images only")?;
                    ensure!(matches!(
                        mime,
                        "image/png" | "image/jpeg" | "image/webp" | "image/heic" | "image/heif"
                    ));
                    (mime, data)
                }
                "input_audio" if media => {
                    only(body, &["format", "data"])?;
                    let mime = match string(&body["format"])? {
                        "wav" => "audio/wav",
                        "mp3" => "audio/mp3",
                        _ => bail!("unsupported audio format"),
                    };
                    (mime, string(&body["data"])?)
                }
                _ => bail!("unsupported content"),
            };
            ensure!(
                !data.is_empty()
                    && data
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
            );
            Ok(json!({"inlineData":{"mimeType":mime, "data":data}}))
        })
        .collect()
}

fn messages(input: &Value, out: &mut Value) -> Result<()> {
    let mut contents = Vec::new();
    let mut system = Vec::new();
    let mut pending = HashMap::new();
    let mut results = Vec::new();
    let mut budget = 512 * 1024;
    for msg in input.as_array().context("missing messages")? {
        let role = string(&msg["role"])?;
        let body = &msg["content"];
        if role == "tool" {
            only(msg, &["role", "tool_call_id", "content"])?;
            let id = string(&msg["tool_call_id"])?;
            let (index, name): (usize, &str) = pending.remove(id).context("unmatched call")?;
            // Gemini consumes parallel results as a single turn, in call order.
            results[index] = json!({"functionResponse":{
                "id":id, "name":name, "response":{"output":string(body)?}
            }});
            if pending.is_empty() {
                contents.push(json!({"role":"user","parts":std::mem::take(&mut results)}));
            }
            continue;
        }
        ensure!(pending.is_empty());
        only(msg, &["role", "content", "tool_calls"])?;
        let calls = &msg["tool_calls"];
        ensure!(role == "assistant" || calls.is_null());
        if matches!(role, "system" | "developer") {
            ensure!(contents.is_empty());
            system.extend(parts(body, false)?);
            continue;
        }
        ensure!(matches!(role, "assistant" | "user"));
        let mut blocks = if body.is_null() {
            Vec::new()
        } else {
            parts(body, role == "user")?
        };
        if !calls.is_null() {
            let calls = calls.as_array().context("invalid calls")?;
            ensure!((1..=128).contains(&calls.len()));
            for call in calls {
                only(call, &["id", "type", "function", "extra_content"])?;
                ensure!(call["type"] == "function");
                let id = string(&call["id"])?;
                let function = &call["function"];
                only(function, &["name", "arguments"])?;
                let name = string(&function["name"])?;
                ensure!(
                    !name.is_empty()
                        && !id.is_empty()
                        && pending.insert(id, (results.len(), name)).is_none()
                );
                results.push(Value::Null);
                let args = string(&function["arguments"])?;
                ensure!(
                    args.len() <= budget && crate::ai::json_within_budget(args.as_bytes(), 8192)
                );
                budget -= args.len();
                let arguments: Value = serde_json::from_str(args)?;
                ensure!(arguments.is_object());
                let mut part = json!({"functionCall":{"id":id,"name":name,"args":arguments}});
                let extra = &call["extra_content"];
                if !extra.is_null() {
                    only(extra, &["google"])?;
                    only(&extra["google"], &["thought_signature"])?;
                    part["thoughtSignature"] =
                        string(&extra["google"]["thought_signature"])?.into();
                }
                blocks.push(part);
            }
        }
        ensure!(!blocks.is_empty());
        let role = if role == "assistant" { "model" } else { "user" };
        contents.push(json!({"role":role, "parts":blocks}));
    }
    ensure!(pending.is_empty() && !contents.is_empty());
    if !system.is_empty() {
        out["systemInstruction"] = json!({"parts":system});
    }
    out["contents"] = Value::Array(contents);
    Ok(())
}

fn tools(input: &Value, out: &mut Value) -> Result<()> {
    let mut functions = Vec::new();
    if !input["tools"].is_null() {
        let tools = input["tools"].as_array().context("invalid tools")?;
        ensure!(tools.len() <= 128);
        for tool in tools {
            only(tool, &["type", "function"])?;
            ensure!(tool["type"] == "function");
            let f = &tool["function"];
            only(f, &["name", "description", "parameters", "strict"])?;
            ensure!(f["strict"].is_null() || f["strict"] == false);
            let mut decl = json!({"name":string(&f["name"])?});
            if !f["parameters"].is_null() {
                ensure!(f["parameters"].is_object());
                decl["parametersJsonSchema"] = f["parameters"].clone();
            }
            if !f["description"].is_null() {
                decl["description"] = string(&f["description"])?.into();
            }
            functions.push(decl);
        }
    }
    let choice = &input["tool_choice"];
    if functions.is_empty() {
        ensure!(choice.is_null() || choice == "none" || choice == "auto");
        return Ok(());
    }
    if !choice.is_null() {
        let config = match choice.as_str() {
            Some("required") => json!({"mode":"ANY"}),
            Some("none") => json!({"mode":"NONE"}),
            Some("auto") => json!({"mode":"AUTO"}),
            None if choice["type"] == "function" => {
                only(choice, &["type", "function"])?;
                only(&choice["function"], &["name"])?;
                let name = string(&choice["function"]["name"])?;
                ensure!(functions.iter().any(|f| f["name"] == name));
                json!({"mode":"ANY","allowedFunctionNames":[name]})
            }
            _ => bail!("invalid tool choice"),
        };
        out["toolConfig"] = json!({"functionCallingConfig":config});
    }
    out["tools"] = json!([{"functionDeclarations":functions}]);
    Ok(())
}

pub(super) fn request(input: &Value, _model: &str, stream: bool) -> Result<Value> {
    only(
        input,
        &[
            "model",
            "messages",
            "stream",
            "stream_options",
            "max_tokens",
            "max_completion_tokens",
            "temperature",
            "top_p",
            "stop",
            "n",
            "tools",
            "tool_choice",
            "response_format",
            "seed",
            "frequency_penalty",
            "presence_penalty",
        ],
    )?;
    ensure!(input["n"].is_null() || input["n"] == 1);
    ensure!(input["max_tokens"].is_null() || input["max_completion_tokens"].is_null());
    if !input["stream_options"].is_null() {
        ensure!(stream);
        only(&input["stream_options"], &["include_usage"])?;
        ensure!(input["stream_options"]["include_usage"].is_boolean());
    }
    let mut out = json!({});
    messages(&input["messages"], &mut out)?;
    tools(input, &mut out)?;
    let mut gen_cfg = json!({});
    for (src, dst) in [
        ("max_tokens", "maxOutputTokens"),
        ("max_completion_tokens", "maxOutputTokens"),
        ("temperature", "temperature"),
        ("top_p", "topP"),
        ("seed", "seed"),
        ("frequency_penalty", "frequencyPenalty"),
        ("presence_penalty", "presencePenalty"),
    ] {
        if !input[src].is_null() {
            let v = &input[src];
            ensure!(match dst {
                "maxOutputTokens" => v.as_u64().is_some_and(|x| x > 0 && x <= i32::MAX as u64),
                "seed" => v.as_i64().is_some_and(|x| i32::try_from(x).is_ok()),
                "topP" => v.as_f64().is_some_and(|x| (0.0..=1.0).contains(&x)),
                "temperature" => v.as_f64().is_some_and(|x| (0.0..=2.0).contains(&x)),
                _ => v.as_f64().is_some_and(|x| (-2.0..=2.0).contains(&x)),
            });
            gen_cfg[dst] = input[src].clone();
        }
    }
    let stop = &input["stop"];
    if !stop.is_null() {
        gen_cfg["stopSequences"] = if let Some(v) = stop.as_str() {
            json!([v])
        } else {
            ensure!(
                stop.as_array()
                    .is_some_and(|a| a.len() <= 5 && a.iter().all(Value::is_string))
            );
            stop.clone()
        };
    }
    let format = &input["response_format"];
    if !format.is_null() {
        only(format, &["type", "json_schema"])?;
        match string(&format["type"])? {
            "text" => (),
            "json_object" => gen_cfg["responseMimeType"] = "application/json".into(),
            "json_schema" => {
                let schema = &format["json_schema"];
                only(schema, &["name", "description", "strict", "schema"])?;
                ensure!(
                    schema["schema"].is_object()
                        && (schema["strict"].is_null() || schema["strict"] == false)
                );
                gen_cfg["responseMimeType"] = "application/json".into();
                gen_cfg["responseJsonSchema"] = schema["schema"].clone();
            }
            _ => bail!("unsupported response format"),
        }
    }
    out["generationConfig"] = gen_cfg;
    Ok(out)
}

fn usage(input: &Value) -> Option<Value> {
    let m = &input["usageMetadata"];
    let prompt = m["promptTokenCount"].as_u64()?;
    let thoughts = m["thoughtsTokenCount"].as_u64().unwrap_or(0);
    let generated = m["candidatesTokenCount"].as_u64()?.checked_add(thoughts)?;
    let total = m["totalTokenCount"]
        .as_u64()
        .or_else(|| prompt.checked_add(generated))?;
    let mut counts =
        json!({"prompt_tokens":prompt,"completion_tokens":generated,"total_tokens":total});
    if thoughts > 0 {
        counts["completion_tokens_details"] = json!({"reasoning_tokens":thoughts});
    }
    Some(counts)
}

#[derive(Default)]
pub(super) struct Stream {
    started: bool,
    finished: bool,
    calls: u16,
}

impl Stream {
    pub(super) fn finished(&self) -> bool {
        self.finished
    }

    fn tool_call(&mut self, part: &Value, streaming: bool) -> Result<Value> {
        let f = &part["functionCall"];
        let args = &f["args"];
        ensure!(f["partialArgs"].is_null() && f["willContinue"] != true);
        ensure!(args.is_object() || args.is_null());
        ensure!(self.calls < 128);
        let id = if f["id"].is_null() {
            format!("call_{}", uuid::Uuid::new_v4().simple())
        } else {
            string(&f["id"])?.to_owned()
        };
        let arguments = if args.is_null() {
            "{}".to_owned()
        } else {
            serde_json::to_string(args)?
        };
        let name = string(&f["name"])?;
        ensure!(!id.is_empty() && !name.is_empty());
        let mut call = json!({"id":id, "type":"function","function":{
            "name":name, "arguments":arguments
        }});
        if streaming {
            call["index"] = self.calls.into();
        }
        self.calls += 1;
        // A multi-step tool client must echo this opaque token with its call.
        if !part["thoughtSignature"].is_null() {
            let signature = string(&part["thoughtSignature"])?;
            call["extra_content"] = json!({"google":{"thought_signature":signature}});
        }
        Ok(call)
    }

    fn candidate(
        &mut self,
        input: &Value,
        streaming: bool,
    ) -> Result<(Value, Option<&'static str>)> {
        ensure!(!self.finished && input["error"].is_null());
        let mut message = json!({});
        if !self.started {
            message["role"] = "assistant".into();
        }
        if input["promptFeedback"]["blockReason"].is_string() {
            ensure!(!self.started && input["candidates"].as_array().is_none_or(Vec::is_empty));
            self.finished = true;
            message["content"] = Value::Null;
            return Ok((message, Some("content_filter")));
        }
        let [c] = input["candidates"]
            .as_array()
            .context("no candidates")?
            .as_slice()
        else {
            bail!("one candidate required")
        };
        ensure!(c.is_object() && (c["index"].is_null() || c["index"] == 0));
        let mut text = String::new();
        let mut tools = Vec::new();
        if let Some(parts) = c["content"].get("parts") {
            for part in parts.as_array().context("missing parts")? {
                if part["thought"] == true {
                    continue;
                }
                ensure!(part["thought"].is_null() || part["thought"] == false);
                if let Some(s) = part["text"].as_str() {
                    text.push_str(s);
                } else if part["functionCall"].is_object() {
                    tools.push(self.tool_call(part, streaming)?);
                } else if !part["thoughtSignature"].is_string() {
                    bail!("unexpected content")
                }
            }
        }
        if !text.is_empty() {
            message["content"] = text.into();
        }
        if !tools.is_empty() {
            message["tool_calls"] = Value::Array(tools);
        }
        let finish = match c["finishReason"].as_str() {
            None if c["finishReason"].is_null() => None,
            Some("STOP") if self.calls > 0 => Some("tool_calls"),
            Some("STOP") => Some("stop"),
            Some("MAX_TOKENS") => Some("length"),
            Some(
                "SAFETY"
                | "RECITATION"
                | "BLOCKLIST"
                | "PROHIBITED_CONTENT"
                | "SPII"
                | "IMAGE_SAFETY"
                | "IMAGE_PROHIBITED_CONTENT",
            ) => Some("content_filter"),
            _ => bail!("provider did not complete"),
        };
        self.finished = finish.is_some();
        if finish == Some("content_filter") {
            message = json!({"content":null});
            if !self.started {
                message["role"] = "assistant".into();
            }
        }
        if !streaming && message["content"].is_null() {
            message["content"] = Value::Null;
        }
        Ok((message, finish))
    }

    pub(super) fn event(&mut self, input: Value) -> Result<Event> {
        ensure!(input.is_object() && input["error"].is_null());
        let counts = usage(&input);
        if input["candidates"].as_array().is_none_or(Vec::is_empty)
            && input["promptFeedback"]["blockReason"].is_null()
        {
            ensure!(input["usageMetadata"].is_object() || input["promptFeedback"].is_object());
            return Ok(match counts {
                Some(u) => Event::Chunk(json!({"choices":[],"usage":u})),
                None => Event::Skip,
            });
        }
        let (delta, finish) = self.candidate(&input, true)?;
        if !self.finished
            && delta["content"].is_null()
            && delta["tool_calls"].is_null()
            && counts.is_none()
        {
            return Ok(Event::Skip);
        }
        self.started = true;
        Ok(Event::Chunk(chunk(delta, finish, counts)))
    }
}

pub(super) fn response(input: Value, alias: &str) -> Result<Value> {
    let (message, reason) = Stream::default().candidate(&input, false)?;
    ensure!(reason.is_some());
    let mut out =
        json!({"model":alias,"choices":[{"index":0,"message":message,"finish_reason":reason}]});
    if let Some(counts) = usage(&input) {
        out["usage"] = counts;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_media_and_generation_settings() {
        let input = json!({"model":"external","messages":[
            {"role":"system","content":"rules"},
            {"role":"user","content":[
                {"type":"text","text":"describe"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,YQ=="}},
                {"type":"input_audio","input_audio":{"format":"mp3","data":"Yg=="}}
            ]},
            {"role":"assistant","content":"hello"},
            {"role":"user","content":"again"}
        ],"max_tokens":24,"top_p":0.5,"stop":"end","response_format":{"type":"json_object"}});
        let out = request(&input, "native", false).unwrap();
        assert!(out.get("model").is_none());
        assert_eq!(out["systemInstruction"]["parts"][0]["text"], "rules");
        assert_eq!(out["contents"][0]["parts"][1]["inlineData"]["data"], "YQ==");
        assert_eq!(
            out["contents"][0]["parts"][2]["inlineData"]["mimeType"],
            "audio/mp3"
        );
        assert_eq!(out["contents"][1]["role"], "model");
        assert_eq!(
            out["generationConfig"],
            json!({"maxOutputTokens":24, "topP":0.5, "stopSequences":["end"],"responseMimeType":"application/json"})
        );
    }

    #[test]
    fn reject_unsupported_and_ambiguous_inputs() {
        let mut body = json!({"messages":[{"role":"user","content":"hey"}]});
        for key in [
            "unmapped",
            "n",
            "base_url",
            "tools",
            "logprobs",
            "stream_options",
        ] {
            body[key] = 2.into();
            assert!(request(&body, "", false).is_err());
            body[key] = Value::Null;
        }
        body["messages"][0]["content"] =
            json!([{"type":"image_url","image_url":{"url":"https://example.test/pic.png"}}]);
        assert!(request(&body, "", false).is_err());
        body["messages"] = json!([{"role":"tool","tool_call_id":"unknown","content":"value"}]);
        assert!(request(&body, "", false).is_err());
    }

    fn candidate(parts: Value) -> Value {
        json!({"candidates":[{"content":{"role":"model","parts":parts}}]})
    }

    #[test]
    fn parallel_tool_results_round_trip_in_call_order() {
        let mut value = candidate(json!([
            {"functionCall":{"name":"first","args":{"v":1},"id":"a"},"thoughtSignature":"opaque"},
            {"functionCall":{"name":"second","id":"b"}}
        ]));
        value["candidates"][0]["finishReason"] = "STOP".into();
        let out = response(value, "external").unwrap();
        let choice = &out["choices"][0];
        assert_eq!(choice["finish_reason"], "tool_calls");
        assert_eq!(
            choice["message"]["tool_calls"][0]["function"]["arguments"],
            r#"{"v":1}"#
        );
        let input = json!({"messages":[{"role":"user","content":"do both"},choice["message"],
            {"role":"tool","tool_call_id":"b","content":"value 2"},
            {"role":"tool","tool_call_id":"a","content":"value 1"}],
            "tools":[{"type":"function","function":{"name":"first","parameters":{"type":"object"}}}],
            "tool_choice":{"type":"function","function":{"name":"first"}}});
        let next = request(&input, "native", false).unwrap();
        assert_eq!(
            next["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
            json!(["first"])
        );
        assert_eq!(
            next["contents"][1]["parts"][0]["thoughtSignature"],
            "opaque"
        );
        let first = &next["contents"][2]["parts"][0]["functionResponse"];
        assert_eq!(first["name"], "first");
        assert_eq!(first["response"]["output"], "value 1");
    }

    #[test]
    fn only_visible_text_and_reported_counts() {
        let mut value = candidate(
            json!([{"thought":true,"text":"hidden"},{"text":"hel"},{"text":"lo","thoughtSignature":"hidden"}]),
        );
        value["candidates"][0]["finishReason"] = "MAX_TOKENS".into();
        value["usageMetadata"] =
            json!({"promptTokenCount":5,"candidatesTokenCount":2,"thoughtsTokenCount":3});
        value["modelVersion"] = "hidden".into();
        let out = response(value, "external").unwrap();
        assert_eq!(out["model"], "external");
        assert_eq!(out["choices"][0]["message"]["content"], "hello");
        assert_eq!(out["choices"][0]["finish_reason"], "length");
        assert!(!out.to_string().contains("hidden"));
        assert_eq!(out["usage"]["completion_tokens"], 5);
        assert_eq!(out["usage"]["total_tokens"], 10);
        assert!(response(json!({"error":{"message":"failed"}}), "").is_err());
        let blocked = response(json!({"promptFeedback":{"blockReason":"SAFETY"}}), "").unwrap();
        assert_eq!(blocked["choices"][0]["finish_reason"], "content_filter");
        assert!(blocked.get("usage").is_none());
    }

    #[test]
    fn stream_requires_explicit_terminal_event() {
        let mut stream = Stream::default();
        let private = candidate(json!([{"thought":true,"text":"hidden"}]));
        assert!(matches!(stream.event(private).unwrap(), Event::Skip));
        let text = candidate(json!([{"text":"hello"}]));
        assert!(response(text.clone(), "").is_err());
        let Event::Chunk(chunk) = stream.event(text.clone()).unwrap() else {
            panic!()
        };
        assert_eq!(chunk["choices"][0]["delta"]["role"], "assistant");
        assert!(!stream.finished());
        let stop = json!({"candidates":[{"finishReason":"STOP"}]});
        let Event::Chunk(chunk) = stream.event(stop).unwrap() else {
            panic!()
        };
        assert_eq!(chunk["choices"][0]["finish_reason"], "stop");
        assert!(stream.finished());
        let counts = json!({"usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":3}});
        let Event::Chunk(chunk) = stream.event(counts).unwrap() else {
            panic!()
        };
        assert_eq!(chunk["usage"]["total_tokens"], 5);
        assert!(stream.event(text).is_err());
    }

    #[test]
    fn never_expose_filtered_text_or_emit_an_incomplete_tool() {
        let mut value = candidate(json!([{"text":"hidden"}]));
        value["candidates"][0]["finishReason"] = "SAFETY".into();
        let out = response(value, "external").unwrap();
        assert!(!out.to_string().contains("hidden"));
        let partial = candidate(json!([{"functionCall":{"name":"f","willContinue":true}}]));
        assert!(Stream::default().event(partial).is_err());
    }
}
