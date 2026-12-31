//! A demand-driven SSE translator. No producer task, queue, or whole-stream
//! buffer. A downstream cancellation drops the upstream body immediately.
use super::{Event, TIMEOUT, anthropic, completion_id, gemini, openai};
use crate::model::AiTarget;
use anyhow::{Result, bail, ensure};
use axum::body::{Body, BodyDataStream, Bytes};
use futures_util::{StreamExt, stream};
use serde_json::Value;
use tokio::time::timeout;

const EVENT_LIMIT: usize = 256 * 1024;
// One large event must not set the working set for the rest of a long stream.
const REUSE_LIMIT: usize = 8 * 1024;
const DONE: &[u8] = b"data: [DONE]\n\n";

/// A completed event can lend its large allocation to its own projected
/// output. Keep the vector private so callers can only emit re-encoded data.
pub(in crate::ai) struct OutputBuffer {
    bytes: Vec<u8>,
    hint: usize,
}

impl OutputBuffer {
    pub(in crate::ai) fn encode(
        self,
        name: Option<&str>,
        value: &Value,
        alias: &str,
    ) -> Result<Bytes> {
        let mut out = self.bytes;
        debug_assert!(out.is_empty());
        out.reserve(self.hint + alias.len() + 192);
        if let Some(name) = name {
            out.extend_from_slice(b"event: ");
            out.extend_from_slice(name.as_bytes());
            out.push(b'\n');
        }
        out.extend_from_slice(b"data: ");
        serde_json::to_writer(&mut out, value)?;
        out.extend_from_slice(b"\n\n");
        // A large provider-only field may project to a tiny delta. Don't let
        // a slow reader pin all the discarded input behind a few output bytes.
        Ok(
            if out.capacity() > REUSE_LIMIT && out.len() < out.capacity() / 4 {
                Bytes::copy_from_slice(&out)
            } else {
                out.into()
            },
        )
    }
}

/// The prefix holds joined data fields. The suffix holds the unfinished line.
/// Split UTF-8, CRLF pairs and the leading BOM may span transport frames.
#[derive(Default)]
pub(in crate::ai) struct Parser {
    first_line_read: bool,
    after_cr: bool,
    count: usize,
    line: usize,
    data: Vec<u8>,
}

impl Parser {
    /// Consume through the first complete event, even when it spans many
    /// frames. Neither protocol decoder can keep a borrowed event alive.
    pub(in crate::ai) fn read<T>(
        &mut self,
        pending: &mut Bytes,
        decode: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<Option<(T, OutputBuffer)>> {
        for (index, &byte) in pending.iter().enumerate() {
            if self.push(byte)? {
                // Detach a small remainder once as we cross the threshold.
                // Repeatedly copying the tail of a batch would be quadratic.
                let start = index + 1;
                *pending = if start == pending.len() {
                    Bytes::new()
                } else if pending.len() > REUSE_LIMIT && pending.len() - start <= REUSE_LIMIT {
                    Bytes::copy_from_slice(&pending[start..])
                } else {
                    pending.slice(start..)
                };
                let event = decode(&self.data);
                let output = self.reset();
                return event.map(|event| Some((event, output)));
            }
        }
        *pending = Bytes::new();
        Ok(None)
    }

    fn reset(&mut self) -> OutputBuffer {
        self.line = 0;
        let hint = self.data.len().min(REUSE_LIMIT);
        // Never expose upstream bytes or trailing capacity in the new frame.
        self.data.clear();
        let bytes = if self.data.capacity() > REUSE_LIMIT {
            std::mem::take(&mut self.data)
        } else {
            Vec::new()
        };
        OutputBuffer { bytes, hint }
    }

    fn push(&mut self, byte: u8) -> Result<bool> {
        let cr = self.after_cr;
        self.after_cr = byte == b'\r';
        if cr && byte == b'\n' {
            return Ok(false);
        }
        self.count += 1;
        ensure!(self.count <= EVENT_LIMIT, "event too large");
        if !matches!(byte, b'\r' | b'\n') {
            self.data.push(byte);
            return Ok(false);
        }
        let mut line = &self.data[self.line..];
        if !self.first_line_read {
            self.first_line_read = true;
            line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        }
        if line.is_empty() {
            self.count = 0;
            if self.line == 0 {
                self.reset();
                return Ok(false);
            }
            return Ok(true);
        }
        if let Some(data) = line.strip_prefix(b"data:") {
            let len = data.strip_prefix(b" ").unwrap_or(data).len();
            let start = self.data.len() - len;
            self.data.copy_within(start.., self.line);
            self.data.truncate(self.line + len);
            self.data.push(b'\n');
        } else if line == b"data" {
            self.data.truncate(self.line);
            self.data.push(b'\n');
        } else {
            if let Some(name) = line.strip_prefix(b"event:") {
                ensure!(name.trim_ascii() != b"error", "provider error event");
            }
            self.data.truncate(self.line);
            if self.line == 0 && self.data.capacity() > REUSE_LIMIT {
                self.reset();
            }
        }
        self.line = self.data.len();
        Ok(false)
    }
}

fn has_content(value: &Value) -> bool {
    let nonempty = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty());
    value["choices"].as_array().is_some_and(|rows| {
        rows.iter().any(|row| {
            let delta = &row["delta"];
            nonempty(&delta["content"])
                || nonempty(&delta["function_call"]["arguments"])
                || delta["tool_calls"].as_array().is_some_and(|tools| {
                    tools
                        .iter()
                        .any(|call| nonempty(&call["function"]["arguments"]))
                })
        })
    })
}

enum Wire {
    OpenAi,
    Anthropic(anthropic::Stream),
    Gemini(gemini::Stream),
}

impl Wire {
    fn event(&mut self, data: &[u8]) -> Result<Event> {
        let bytes = data.trim_ascii();
        if bytes.is_empty() {
            return Ok(Event::Skip);
        }
        if bytes == b"[DONE]" {
            ensure!(matches!(self, Self::OpenAi));
            return Ok(Event::Done);
        }
        ensure!(crate::ai::json_within_budget(bytes, 16_384));
        let mut value: Value = serde_json::from_slice(bytes)?;
        ensure!(value.is_object() && value["error"].is_null());
        match self {
            Self::OpenAi => {
                openai::filter_chat(&mut value, true)?;
                Ok(Event::Chunk(value))
            }
            Self::Anthropic(state) => state.event(value),
            Self::Gemini(state) => state.event(value),
        }
    }
}

struct Decoder {
    upstream: BodyDataStream,
    pending: Bytes,
    parser: Parser,
    wire: Wire,
    alias: String,
    id: String,
    created: i64,
    sent: bool,
    content: bool,
    usage: Option<crate::llm::ReportedUsage>,
    slot: crate::llm::StreamUsage,
}

impl Decoder {
    async fn next(&mut self) -> Result<Option<Bytes>> {
        // Messages translates its message_stop into a final Chat chunk with
        // the most recent counters, followed by our own [DONE] on this poll.
        if matches!(&self.wire, Wire::Anthropic(state) if state.finished()) {
            return Ok(None);
        }
        loop {
            if self.pending.is_empty() {
                match self.upstream.next().await {
                    Some(frame) => self.pending = frame?,
                    None if matches!(&self.wire, Wire::Gemini(state) if state.finished())
                        && self.parser.count == 0 =>
                    {
                        return Ok(None);
                    }
                    None => bail!("incomplete event stream"),
                }
                // Also yield on a run of immediately-ready, metadata-only
                // frames so an idle input cannot starve timers and shutdown.
                tokio::task::consume_budget().await;
            }
            let Some((event, output)) = self
                .parser
                .read(&mut self.pending, |data| self.wire.event(data))?
            else {
                continue;
            };
            match event {
                Event::Skip => {
                    drop(output);
                    tokio::task::consume_budget().await;
                    continue;
                }
                Event::Done => {
                    ensure!(self.sent, "empty event stream");
                    return Ok(None);
                }
                Event::Chunk(mut value) => {
                    let usage = &value["usage"];
                    if let (Some(input), Some(output)) = (
                        usage["prompt_tokens"].as_u64(),
                        usage["completion_tokens"].as_u64(),
                    ) {
                        self.usage = Some(crate::llm::ReportedUsage(input, output));
                    }
                    value["id"] = self.id.as_str().into();
                    value["created"] = self.created.into();
                    value["model"] = self.alias.as_str().into();
                    value["object"] = "chat.completion.chunk".into();
                    let out = output.encode(None, &value, &self.alias)?;
                    if !self.content
                        && !matches!(&self.wire, Wire::Anthropic(state) if !state.in_block())
                        && has_content(&value)
                    {
                        self.slot.mark_content();
                        self.content = true;
                    }
                    self.sent = true;
                    return Ok(Some(out));
                }
            }
        }
    }
}

pub(super) fn translate(
    body: Body,
    target: &AiTarget,
    slot: crate::llm::StreamUsage,
) -> Result<Body> {
    let wire = match target.provider.as_str() {
        "openai" => Wire::OpenAi,
        "anthropic" => Wire::Anthropic(Default::default()),
        "gemini" => Wire::Gemini(Default::default()),
        _ => bail!("unknown provider"),
    };
    let decoder = Decoder {
        upstream: body.into_data_stream(),
        pending: Bytes::new(),
        parser: Parser::default(),
        wire,
        alias: target.alias.clone(),
        id: completion_id(),
        created: chrono::Utc::now().timestamp(),
        sent: false,
        content: false,
        slot,
        usage: None,
    };
    let events = stream::try_unfold(Some(decoder), |state| async move {
        let Some(mut decoder) = state else {
            return Ok(None);
        };
        match timeout(TIMEOUT, decoder.next()).await {
            Ok(Ok(Some(bytes))) => Ok(Some((bytes, Some(decoder)))),
            Ok(Ok(None)) => {
                if let Some(usage) = decoder.usage {
                    decoder.slot.finish(usage);
                }
                Ok(Some((Bytes::from_static(DONE), None)))
            }
            // Neither protocol failures nor error bodies may reveal prompts,
            // credentials, or provider details. Never synthesize a clean EOF.
            Ok(Err(cause)) => Err(crate::ai::adapters::stream_failure(Some(&cause))),
            Err(_) => Err(crate::ai::adapters::stream_failure(None)),
        }
    });
    Ok(Body::from_stream(events))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn large_chat_hands_off_its_scratch_but_tiny_projections_detach() {
        for (content, private, reuse) in [
            (
                "松".to_owned() + &"x".repeat(248 * 1024),
                "secret".to_owned(),
                true,
            ),
            (String::new(), "secret".repeat(40 * 1024), false),
        ] {
            let mut parser = Parser {
                data: Vec::with_capacity(EVENT_LIMIT),
                ..Parser::default()
            };
            let allocation = parser.data.as_ptr();
            let input = json!({"choices":[{"delta":{"content":content}}],"private":private});
            let mut pending = Bytes::from(format!("data: {input}\n\ndata: [DONE]\n\n"));
            let mut wire = Wire::OpenAi;
            let (Event::Chunk(value), output) = parser
                .read(&mut pending, |data| wire.event(data))
                .unwrap()
                .unwrap()
            else {
                panic!("expected chat delta");
            };
            assert!(output.bytes.is_empty());
            assert_eq!(output.bytes.as_ptr(), allocation);
            assert!(parser.data.capacity() <= REUSE_LIMIT);
            let frame = output.encode(None, &value, "alias").unwrap();
            assert_eq!(frame.as_ptr() == allocation, reuse);
            assert_eq!(frame, format!("data: {value}\n\n"));
            assert_eq!(value["choices"][0]["delta"]["content"], content);
            assert!(value.get("private").is_none());
            assert!(matches!(
                parser.read(&mut pending, |data| wire.event(data)),
                Ok(Some((Event::Done, _)))
            ));
        }
    }

    #[tokio::test]
    async fn fragmented_escaped_tool_arguments_and_bad_input_never_share_output() {
        let arguments = "松🌲\n\"\\\0".repeat(512);
        let chunk = json!({"choices":[{"delta":{
            "tool_calls":[{"function":{"arguments":arguments}}]
        }}],"private":"hidden"});
        let escaped = chunk
            .to_string()
            .replace('松', r"\u677e")
            .replace('🌲', r"\ud83c\udf32");
        let wire = Bytes::from(format!(
            "data: {escaped}\r\n\r\ndata: {{\"private\":\"{}\"\r\n\r\ndata: [DONE]\r\n\r\n",
            "hidden".repeat(2048)
        ));
        let source = stream::unfold(wire, |mut bytes| async move {
            (!bytes.is_empty()).then(|| (Ok::<_, std::io::Error>(bytes.split_to(1)), bytes))
        });
        let target = AiTarget {
            provider: "openai".into(),
            alias: "public-alias".into(),
            ..Default::default()
        };
        let mut frames = translate(Body::from_stream(source), &target, Default::default())
            .unwrap()
            .into_data_stream();
        let first = frames.next().await.unwrap().unwrap();
        assert!(frames.next().await.unwrap().is_err());
        let data = first
            .strip_prefix(b"data: ")
            .unwrap()
            .strip_suffix(b"\n\n")
            .unwrap();
        let public: Value = serde_json::from_slice(data).unwrap();
        assert_eq!(public["model"], "public-alias");
        assert!(public.get("private").is_none());
        assert_eq!(
            public["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
            arguments
        );
    }

    #[test]
    fn burst_releases_scratch_and_detaches_the_small_pending_tail() {
        let owner: Arc<[u8]> = format!("data:{}\n\ndata: small\n\n", "x".repeat(EVENT_LIMIT - 7))
            .into_bytes()
            .into();
        let original = Arc::downgrade(&owner);
        let mut pending = Bytes::from_owner(owner);
        let mut parser = Parser::default();
        let large = parser.read(&mut pending, |data| Ok(data.len())).unwrap();
        assert_eq!(large.map(|(len, _)| len), Some(EVENT_LIMIT - 6));
        assert!(parser.data.capacity() <= REUSE_LIMIT);
        assert!(original.upgrade().is_none());
        assert_eq!(pending, "data: small\n\n");
        for _ in 0..4096 {
            let small = parser
                .read(&mut pending, |data| Ok(data == b"small\n"))
                .unwrap();
            assert_eq!(small.map(|(value, _)| value), Some(true));
            assert!(parser.data.capacity() <= REUSE_LIMIT);
            assert!(pending.is_empty());
            pending = Bytes::from_static(b"data: small\n\n");
        }
    }

    #[test]
    fn metadata_releases_scratch_and_still_counts_towards_the_event_limit() {
        let mut parser = Parser::default();
        let mut pending = Bytes::from(format!(":{}\r\n", "x".repeat(EVENT_LIMIT - 4)));
        assert!(parser.read(&mut pending, |_| Ok(())).unwrap().is_none());
        assert!(parser.data.capacity() <= REUSE_LIMIT);
        let mut next = Bytes::from_static(b"data: x\n\n");
        assert!(parser.read(&mut next, |_| Ok(())).is_err());
    }

    #[test]
    fn multiple_data_lines_survive_large_ignored_fields_and_mixed_delimiters() {
        let wire = format!(
            "\u{feff}data: a\r\n: {}\rdata:\ndata\r\ndata:  b\r\n\r\n",
            "x".repeat(32 * 1024)
        );
        for size in [1, 2, 3, 511, 65_536] {
            let mut parser = Parser::default();
            let mut seen = Vec::new();
            for chunk in wire.as_bytes().chunks(size) {
                let mut pending = Bytes::copy_from_slice(chunk);
                while !pending.is_empty() {
                    if let Some((data, _)) =
                        parser.read(&mut pending, |data| Ok(data.to_vec())).unwrap()
                    {
                        seen.push(data);
                    }
                }
            }
            assert_eq!(seen, [b"a\n\n\n b\n".to_vec()]);
            assert_eq!(parser.count, 0);
            assert!(parser.data.capacity() <= REUSE_LIMIT);
        }
    }
}
