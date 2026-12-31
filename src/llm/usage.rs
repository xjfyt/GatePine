//! Retain at most one small JSON document or SSE event. The event buffer also
//! holds joined SSE data lines. Unknown JSON fields are skipped by serde.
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
    after_cr: bool,
    first_line_read: bool,
    input: Option<u64>,
    pair: Option<Pair>,
}

impl Observer {
    pub(super) fn feed(&mut self, bytes: &[u8], stream: bool) -> bool {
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
        for &byte in bytes {
            let cr = self.after_cr;
            self.after_cr = byte == b'\r';
            if cr && byte == b'\n' {
                continue;
            }
            if matches!(byte, b'\n' | b'\r') && self.line == self.buffer.len() {
                if !self.buffer.is_empty() {
                    self.dispatch();
                }
                self.event_len = 0;
                if self.buffer.capacity() > SSE_REUSE_LIMIT {
                    self.buffer = Vec::new();
                } else {
                    self.buffer.clear();
                }
                self.first_line_read = true;
                self.line = 0;
                continue;
            }
            self.event_len += 1;
            if self.event_len > DOCUMENT {
                return false;
            }
            if matches!(byte, b'\n' | b'\r') {
                self.end_line();
            } else {
                self.buffer.push(byte);
            }
        }
        true
    }

    fn end_line(&mut self) {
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

    fn dispatch(&mut self) {
        if self.buffer.starts_with(b"[DONE]") {
            return;
        }
        let Ok(report) = serde_json::from_slice::<Report>(&self.buffer) else {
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
            self.dispatch();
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
        let large = format!(
            "\u{feff}data: {{\"text\":\"{}\",\r\ndata: \"usage\":{{\"input_tokens\":1,\"output_tokens\":2}}}}\r\n",
            "x".repeat(48 * 1024)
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
}
