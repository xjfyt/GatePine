//! Only the private usage observer needs this projection. Never feed these bytes
//! back to the proxy or a provider adapter: message text is deliberately lossy.
use crate::sse;

const BLOCK: usize = 2048;
const EDGE: usize = 32;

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
        let mut inside = self.quoted && (!self.escaped || short_escape(block[0]));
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
                // Only remove complete, valid two-byte escapes. Leave Unicode,
                // malformed and split escapes to the original JSON decoder.
                if inside {
                    inside = i + 1 == BLOCK || short_escape(block[i + 1]);
                    if i + 1 == left {
                        left += 1;
                    }
                    if i + 1 == right {
                        right -= 1;
                    }
                }
            }
        }
        self.escaped = next > BLOCK;
        if inside && let Some((left, right)) = removable(block, left, right) {
            buf.copy_within(start + right.., start + left);
            buf.truncate(buf.len() - (right - left));
        }
    }
}

fn short_escape(byte: u8) -> bool {
    matches!(byte, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't')
}

fn removable(block: &[u8], left: usize, right: usize) -> Option<(usize, usize)> {
    // Report only recognizes short ASCII keys and event tags (at most 20
    // bytes). Even if both edges contain only short escapes, we keep at least
    // (2 * EDGE - 4) / 2 decoded bytes, allowing for four hex digits carried
    // over from a preceding Unicode escape. Never touch syntax or controls.
    // Revisit this invariant before observing any arbitrary string values.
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
