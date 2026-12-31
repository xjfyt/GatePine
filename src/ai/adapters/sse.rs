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
const DONE: &[u8] = b"data: [DONE]\n\n";

/// Advance one byte at a time. This handles split UTF-8, a split CRLF pair,
/// comments, a leading BOM, and multi-line data without rescanning any text.
#[derive(Default)]
pub(in crate::ai) struct Parser {
    first_line_read: bool,
    after_cr: bool,
    count: usize,
    line: Vec<u8>,
    pub(in crate::ai) data: Vec<u8>,
}

impl Parser {
    pub(in crate::ai) fn push(&mut self, byte: u8) -> Result<bool> {
        let cr = self.after_cr;
        self.after_cr = byte == b'\r';
        if cr && byte == b'\n' {
            return Ok(false);
        }
        self.count += 1;
        ensure!(self.count <= EVENT_LIMIT, "event too large");
        if !matches!(byte, b'\r' | b'\n') {
            self.line.push(byte);
            return Ok(false);
        }
        let mut line = self.line.as_slice();
        if !self.first_line_read {
            self.first_line_read = true;
            line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        }
        if line.is_empty() {
            self.line.clear();
            self.count = 0;
            return Ok(!self.data.is_empty());
        }
        if let Some(data) = line.strip_prefix(b"data:") {
            self.data
                .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
            self.data.push(b'\n');
        } else if line == b"data" {
            self.data.push(b'\n');
        } else if let Some(name) = line.strip_prefix(b"event:") {
            ensure!(name.trim_ascii() != b"error", "provider error event");
        }
        self.line.clear();
        Ok(false)
    }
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
    usage: Option<crate::llm::ReportedUsage>,
    slot: crate::llm::StreamUsage,
}

impl Decoder {
    async fn next(&mut self) -> Result<Option<Bytes>> {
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
            for (index, &byte) in self.pending.iter().enumerate() {
                if !self.parser.push(byte)? {
                    continue;
                }
                let event_len = self.parser.data.len();
                let event = self.wire.event(&self.parser.data)?;
                self.parser.data.clear();
                match event {
                    Event::Skip => continue,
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
                        let mut out = Vec::with_capacity(event_len + self.alias.len() + 192);
                        out.extend_from_slice(b"data: ");
                        serde_json::to_writer(&mut out, &value)?;
                        out.extend_from_slice(b"\n\n");
                        self.sent = true;
                        self.pending = self.pending.slice(index + 1..);
                        return Ok(Some(out.into()));
                    }
                }
            }
            self.pending = Bytes::new();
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
