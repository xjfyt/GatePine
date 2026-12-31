//! Retain at most one small JSON document or SSE event. The event buffer also
//! holds joined SSE data lines. Unknown JSON fields are skipped by serde.
mod projection;
#[cfg(test)]
mod split_tests;

use crate::sse;
use serde::Deserialize;

pub(super) const DOCUMENT: usize = 64 * 1024;
pub(super) const STREAM: usize = 8 * 1024 * 1024;
const SSE_REUSE_LIMIT: usize = 8 * 1024;
type Pair = (u64, u64);

#[derive(Deserialize, Default)]
struct Counts {
    #[serde(alias = "prompt_tokens", alias = "promptTokenCount")]
    input_tokens: Option<u64>,
    #[serde(alias = "completion_tokens", alias = "candidatesTokenCount")]
    output_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct Nested {
    usage: Option<Counts>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    MessageStart,
    MessageDelta,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Report {
    #[serde(default, rename = "type")]
    event: Event,
    #[serde(alias = "usageMetadata")]
    usage: Option<Counts>,
    message: Option<Nested>,
    response: Option<Nested>,
}

#[derive(Default)]
pub(super) struct Observer {
    buffer: Vec<u8>,
    total: usize,
    event_len: usize,
    line: usize,
    projection: projection::Line,
    after_cr: bool,
    first_line_read: bool,
    input: Option<u64>,
    pair: Option<Pair>,
}

impl Observer {
    pub(super) fn feed(&mut self, bytes: &[u8], stream: bool) -> bool {
        self.observe::<true>(bytes, stream)
    }

    // Tests use the unprojected path for a byte-for-byte reference reader.
    fn observe<const PROJECT: bool>(&mut self, bytes: &[u8], stream: bool) -> bool {
        self.total = self.total.saturating_add(bytes.len());
        if !stream {
            if self.total > DOCUMENT {
                return false;
            }
            if self.total > self.buffer.capacity() {
                self.buffer
                    .reserve_exact(self.total.next_power_of_two() - self.buffer.len());
            }
            self.buffer.extend_from_slice(bytes);
            return true;
        }
        if self.total > STREAM {
            return false;
        }
        let mut rest = bytes;
        while let Some(part) = sse::next(&mut rest, &mut self.after_cr) {
            if part.end.is_some() && part.bytes.is_empty() && self.line == self.buffer.len() {
                if !self.buffer.is_empty() {
                    self.dispatch(Self::parse(&self.buffer));
                }
                self.reset();
                continue;
            }
            self.event_len += part.bytes.len() + usize::from(part.end.is_some());
            if self.event_len > DOCUMENT {
                return false;
            }
            // A complete data-only LF event can be read directly while the
            // upstream chunk is borrowed. Never keep the slice between polls.
            if part.end == Some(b'\n')
                && rest.starts_with(b"\n")
                && self.buffer.is_empty()
                && let Some(data) = part.bytes.strip_prefix(b"data:")
            {
                self.dispatch(Self::parse(data.strip_prefix(b" ").unwrap_or(data)));
                self.reset();
                rest = &rest[1..];
                continue;
            }
            if PROJECT {
                self.projection
                    .append(&mut self.buffer, self.line, part.bytes);
            } else {
                sse::append(&mut self.buffer, part.bytes);
            }
            if part.end.is_some() {
                self.end_line();
            }
        }
        true
    }

    fn reset(&mut self) {
        if self.event_len > SSE_REUSE_LIMIT || self.buffer.capacity() > SSE_REUSE_LIMIT {
            self.buffer = Vec::new();
        } else {
            self.buffer.clear();
        }
        self.event_len = 0;
        self.first_line_read = true;
        self.line = 0;
    }

    fn end_line(&mut self) {
        self.projection = projection::Line::default();
        let mut line = &self.buffer[self.line..];
        if !self.first_line_read {
            self.first_line_read = true;
            line = line.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(line);
        }
        if let Some(data) = line.strip_prefix(b"data:") {
            let data = data.strip_prefix(b" ").unwrap_or(data);
            let len = data.len();
            let start = self.buffer.len() - len;
            self.buffer.copy_within(start.., self.line);
            self.buffer.truncate(self.line + len);
            self.buffer.push(b'\n');
            self.line = self.buffer.len();
        } else if line == b"data" {
            self.buffer.truncate(self.line);
            self.buffer.push(b'\n');
            self.line += 1;
        } else {
            self.buffer.truncate(self.line);
        }
    }

    fn parse(data: &[u8]) -> Option<Report> {
        if data.starts_with(b"[DONE]") {
            return None;
        }
        serde_json::from_slice(data).ok()
    }

    fn dispatch(&mut self, report: Option<Report>) {
        let Some(report) = report else {
            return;
        };
        // Anthropic reports input in message_start and cumulative output in
        // message_delta. The initial output value alone is not a final count.
        if matches!(report.event, Event::MessageStart) {
            self.input = report
                .message
                .and_then(|m| m.usage)
                .and_then(|u| u.input_tokens);
            return;
        }
        let usage = report
            .usage
            .or_else(|| report.response.and_then(|r| r.usage));
        if let Some(mut usage) = usage {
            if matches!(report.event, Event::MessageDelta) {
                usage.input_tokens = usage.input_tokens.or(self.input);
            }
            if let Some(pair) = usage.input_tokens.zip(usage.output_tokens) {
                self.pair = Some(pair);
            }
        }
    }

    pub(super) fn finish(mut self, stream: bool) -> Option<Pair> {
        if !stream {
            self.dispatch(Self::parse(&self.buffer));
        }
        self.pair
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_stream_releases_large_scratch_without_losing_usage() {
        let mut observer = Observer::default();
        // Many short items exercise large-event release even when the
        // observer can compact a single long escaped or UTF-8 string.
        let large = format!(
            "\u{feff}data: {{\"items\":[{}null],\r\ndata: \"usage\":{{\"input_tokens\":1,\"output_tokens\":2}}}}\r\n",
            r#""松","#.repeat(8 * 1024)
        );
        for part in large.as_bytes().chunks(73) {
            assert!(observer.feed(part, true));
        }
        assert!(observer.buffer.capacity() > SSE_REUSE_LIMIT);
        assert!(observer.feed(b"\r\n", true));
        assert!(observer.buffer.capacity() <= SSE_REUSE_LIMIT);
        for _ in 0..4096 {
            assert!(observer.feed(b"data: {\"delta\":\"x\"}\n\n", true));
        }
        assert!(observer.buffer.capacity() <= SSE_REUSE_LIMIT);
        // A BOM can be stripped only at the start of the stream.
        assert!(observer.feed(
            b"\xef\xbb\xbfdata: {\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}\n\n",
            true
        ));
        assert_eq!(observer.finish(true), Some((1, 2)));
    }

    #[test]
    fn complete_single_line_does_not_allocate_event_scratch() {
        let mut observer = Observer::default();
        let head = format!(
            "data: {{\"delta\":\"{}\",\"usage\":{{\"prompt_tokens\":3,\"completion_tokens\":0}}}}\n\n",
            "x".repeat(60 * 1024)
        );
        assert!(observer.feed(head.as_bytes(), true));
        assert_eq!(observer.buffer.capacity(), 0);
        assert_eq!(observer.pair, Some((3, 0)));
        assert!(observer.feed(b"data:[DONE]\n\n", true));
        assert_eq!(observer.finish(true), Some((3, 0)));

        let mut too_large = Observer::default();
        let event = format!("data:{}\n\n", "x".repeat(DOCUMENT - 5));
        assert!(!too_large.feed(event.as_bytes(), true));
        assert_eq!(too_large.buffer.capacity(), 0);
    }

    #[test]
    fn borrowed_and_split_readers_agree_on_terminal_usage_and_empty_lines() {
        let first =
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":11}}}";
        let last = "data:{\"type\":\"message_delta\",\"usage\":{\"output_tokens\":3}}";
        for separator in ["\n\n", "\r\r", "\r\n\r\n", "\n\r\n"] {
            for prefix in ["", "\u{feff}", ":note\r\n"] {
                let stream = format!("{prefix}{first}{separator}{last}{separator}data: [DONE]\n\n");
                for split in 0..=stream.len() {
                    let mut observer = Observer::default();
                    let (a, b) = stream.as_bytes().split_at(split);
                    for chunk in [a, b"", b] {
                        assert!(observer.feed(chunk, true));
                    }
                    assert_eq!(observer.finish(true), Some((11, 3)));
                }
            }
        }
    }
}
