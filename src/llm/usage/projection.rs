//! Only the private usage observer needs this projection. Never feed these bytes
//! back to the proxy or a provider adapter: message text is deliberately lossy.
use crate::sse;

const BLOCK: usize = 2048;
const EDGE: usize = 32;
// The longest key or tag accepted by Report is candidatesTokenCount.
// Keep a longer, literal gap even when the retained edges consist solely
// of six-byte escapes. Revisit before observing arbitrary string values.
const GAP: usize = "candidatesTokenCount".len() + 1;

#[derive(Default)]
pub(super) struct Line {
    pending: u16,
    quoted: bool,
    escaped: bool,
}

impl Line {
    /// The caller has already charged the full raw fragment to both limits.
    /// Keep the scan linear even for one-byte reads. Only complete, fixed-size
    /// blocks are examined; the final piece is passed through verbatim.
    pub(super) fn append(&mut self, buf: &mut Vec<u8>, line: usize, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let needed = BLOCK - usize::from(self.pending);
            if bytes.len() < needed {
                self.pending += bytes.len() as u16;
                sse::append(buf, bytes);
                break;
            }
            let (piece, rest) = bytes.split_at(needed);
            sse::append(buf, piece);
            self.pending = 0;
            bytes = rest;
            let field = &buf[line..];
            let field = field.strip_prefix(b"\xef\xbb\xbf").unwrap_or(field);
            if field.starts_with(b"data:") {
                self.scan(buf);
            }
        }
    }

    fn scan(&mut self, buf: &mut Vec<u8>) {
        let start = buf.len() - BLOCK;
        let block = &buf[start..];
        // A split escape is always kept in the two retained edges. Check
        // its second byte without treating an escaped quote as syntax.
        let mut unicode = self.escaped && block[0] == b'u';
        let mut inside = self.quoted && (!self.escaped || unicode || short_escape(block[0]));
        let mut next = usize::from(self.escaped);
        let (mut left, mut right) = (EDGE, BLOCK - EDGE);
        for i in memchr::memchr2_iter(b'"', b'\\', block) {
            if i < next {
                continue; // quote or backslash consumed by a preceding slash
            }
            if block[i] == b'"' {
                inside = false;
                self.quoted = !self.quoted;
            } else if self.quoted {
                next = i + 2;
                if !inside {
                    continue;
                }
                if i + 1 < BLOCK && !short_escape(block[i + 1]) {
                    if block[i + 1] != b'u' {
                        inside = false;
                        continue;
                    }
                    unicode = true;
                    if i >= right {
                        // The whole escape, including a possible split pair,
                        // is in the retained suffix. Leave validation to serde.
                        continue;
                    }
                    let Some(width) = scalar_width(block, i) else {
                        inside = false;
                        continue;
                    };
                    next = i + width;
                }
                // Never cut a short escape, a BMP escape or a surrogate pair.
                if i < left && left < next {
                    left = next;
                }
                if i < right && right < next {
                    right = i;
                }
            }
        }
        self.escaped = next > BLOCK;
        if inside && let Some((mut left, right)) = removable(block, left, right) {
            if unicode {
                buf[start + left..start + left + GAP].fill(b'x');
                left += GAP;
            }
            buf.copy_within(start + right.., start + left);
            buf.truncate(buf.len() - (right - left));
        }
    }
}

// Accept only four hex digits. In particular, never accept a sign.
fn code_unit(bytes: &[u8]) -> Option<u16> {
    let mut unit = 0;
    for &digit in bytes.strip_prefix(br"\u")?.get(..4)? {
        unit = (unit << 4) | char::from(digit).to_digit(16)? as u16;
    }
    Some(unit)
}

fn scalar_width(block: &[u8], i: usize) -> Option<usize> {
    match code_unit(&block[i..])? {
        0xd800..=0xdbff => matches!(code_unit(&block[i + 6..])?, 0xdc00..=0xdfff).then_some(12),
        // A low surrogate in the first six positions may belong to a high
        // surrogate starting in the preceding block. It is always retained.
        0xdc00..=0xdfff if i >= 6 => None,
        _ => Some(6),
    }
}

fn short_escape(byte: u8) -> bool {
    matches!(byte, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't')
}

fn removable(block: &[u8], left: usize, right: usize) -> Option<(usize, usize)> {
    // Without Unicode escapes the two edges alone keep more than 20
    // decoded bytes, even with short escapes and partial edge sequences.
    if block.iter().any(|&byte| byte < 0x20) {
        return None;
    }
    let boundary = |&i: &usize| block[i] & 0xc0 != 0x80;
    let left = (left..=left + 3).find(boundary)?;
    let right = (right - 3..=right).rev().find(boundary)?;
    // Delete only complete scalar values. Both edges remain non-continuation
    // boundaries, so even invalid UTF-8 cannot be spliced into a valid string.
    std::str::from_utf8(&block[left..right]).ok()?;
    Some((left, right))
}

#[cfg(test)]
mod tests {
    use super::super::{DOCUMENT, Observer, Pair, SSE_REUSE_LIMIT};
    use super::{BLOCK, EDGE};

    fn compare(wire: &[u8], width: usize) -> (bool, Option<Pair>, usize) {
        let (mut raw, mut projected) = (Observer::default(), Observer::default());
        let (mut accepted, mut peak) = (true, 0);
        for bytes in wire.chunks(width) {
            accepted = raw.observe::<false>(bytes, true);
            assert_eq!(projected.feed(bytes, true), accepted);
            assert_eq!(projected.total, raw.total);
            assert_eq!(projected.event_len, raw.event_len);
            assert_eq!(projected.input, raw.input);
            assert_eq!(projected.pair, raw.pair);
            peak = peak.max(projected.buffer.capacity());
            if !accepted {
                break;
            }
        }
        let pair = raw.finish(true);
        assert_eq!(projected.finish(true), pair);
        (accepted, pair, peak)
    }

    #[test]
    fn dense_surrogates_bmp_and_short_escapes_use_small_scratch() {
        let unit = r#"\u677e\u6797\uD83c\udF32 ASCII \u0061\u0000\u0022\u005c\n\"\\"#;
        let body = unit.repeat(60 * 1024 / unit.len());
        for shift in 0..12 {
            let wire = format!(
                "\u{feff}data: {{\"type\":\"{}{}\",\r\ndata: \"usage\":{{\"input_tokens\":7,\"output_tokens\":0}}}}\r\n\r\n",
                "x".repeat(shift),
                body
            );
            for width in [73, 2049, 16_384] {
                let (ok, pair, peak) = compare(wire.as_bytes(), width);
                assert!(ok);
                assert_eq!(pair, Some((7, 0)));
                assert!(peak <= SSE_REUSE_LIMIT, "shift={shift}, width={width}");
            }
            if shift == 0 {
                let mut observer = Observer::default();
                for byte in wire.as_bytes().chunks(1) {
                    assert!(observer.feed(byte, true));
                    assert!(observer.buffer.capacity() <= SSE_REUSE_LIMIT);
                }
                assert_eq!(observer.buffer.capacity(), 0);
                assert_eq!(observer.finish(true), Some((7, 0)));
            }
        }
    }

    #[test]
    fn complete_pairs_and_malformed_sequences_at_every_cut() {
        let end = b"\",\"usage\":{\"input_tokens\":7,\"output_tokens\":3}}\r\n\r\n";
        for field in ["type", "text"] {
            let head = format!("data: {{\"{field}\":\"");
            let mut wire = vec![b'a'; BLOCK * 4];
            wire[..head.len()].copy_from_slice(head.as_bytes());
            wire.extend_from_slice(end);
            for edge in [BLOCK + EDGE, 2 * BLOCK - EDGE, 2 * BLOCK] {
                for offset in edge - 11..=edge + 1 {
                    for marker in [
                        br"\ud83c\uDf32".as_slice(),
                        br"\uD800\udc00",
                        br"\uDBFF\uDFFF",
                        br"\ud83c\u0061",
                        br"\uDC00",
                        br"\uD800\uD800",
                        br"\u+123",
                        br"\u12g4",
                        b"\\u8868\xc3",
                        b"\x80\\ud83c\\udf32",
                    ] {
                        let range = offset..offset + marker.len();
                        wire[range.clone()].copy_from_slice(marker);
                        compare(&wire, 2047);
                        wire[range].fill(b'a');
                    }
                }
            }
        }
    }

    fn disguised(head: &str, name: &str, tail: &str) -> String {
        use std::fmt::Write;
        let prefix = name.len() - 12;
        let mut wire = String::from("data:");
        wire.push_str(&" ".repeat(BLOCK - wire.len() - head.len() - prefix));
        wire.push_str(head);
        wire.push_str(&name[..prefix]);
        assert_eq!(wire.len(), BLOCK);
        // Six escapes straddle each retained boundary. Without the literal
        // gap the two fragments would decode to the recognized name.
        for (i, byte) in name[prefix..].bytes().enumerate() {
            if i == 6 {
                wire.push_str(&"z".repeat(BLOCK - 72));
            }
            write!(wire, "\\u{byte:04x}").unwrap();
        }
        assert_eq!(wire.len(), BLOCK * 2);
        wire.push_str(tail);
        wire.push_str("\r\n\r\n");
        wire
    }

    #[test]
    fn escaped_ascii_cannot_turn_into_a_known_key_or_event() {
        let key = disguised(
            r#"{"usageMetadata":{"promptTokenCount":1,""#,
            "candidatesTokenCount",
            r#"":7}}"#,
        );
        let start =
            "data:{\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n";
        let tag = disguised(
            r#"{"type":""#,
            "message_delta",
            r#"","usage":{"output_tokens":2}}"#,
        );
        for wire in [key, format!("{start}{tag}")] {
            for width in [1, 73, 2048, 4095, 16_384] {
                let (ok, pair, _) = compare(wire.as_bytes(), width);
                assert!(ok);
                assert_eq!(pair, None);
            }
        }
    }

    #[test]
    fn unicode_payload_keeps_the_raw_document_limit() {
        let head = r#"data:{"body":""#;
        let tail = "\",\"usage\":{\"input_tokens\":3,\"output_tokens\":9}}\n";
        let unit = r"\u4e2d\ud83c\udf32";
        for size in [DOCUMENT - 1, DOCUMENT, DOCUMENT + 1] {
            let body_len = size - head.len() - tail.len();
            let text = unit.repeat(body_len / unit.len());
            let pad = "x".repeat(body_len % unit.len());
            let wire = format!("{head}{text}{pad}{tail}\n");
            let (ok, pair, _) = compare(wire.as_bytes(), 257);
            assert_eq!(ok, size <= DOCUMENT);
            assert_eq!(pair, ok.then_some((3, 9)));
        }
    }
}
