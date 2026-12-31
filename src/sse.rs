//! Line fragments shared by the translating and passive SSE readers. They use
//! different accounting and error policies, so each enforces its own budget
//! before copying. Nothing here owns a transport frame or queues events.

pub(crate) struct Part<'a> {
    pub bytes: &'a [u8],
    pub end: Option<u8>,
}

/// A CR closes a line immediately, even across frame boundaries. Once consumed,
/// an optional LF after it is part of that same terminator.
pub(crate) fn next<'a>(input: &mut &'a [u8], after_cr: &mut bool) -> Option<Part<'a>> {
    if *after_cr && !input.is_empty() {
        *after_cr = false;
        if input[0] == b'\n' {
            *input = &input[1..];
        }
    }
    if input.is_empty() {
        return None;
    }
    let raw = *input;
    if let Some(i) = memchr::memchr2(b'\r', b'\n', raw) {
        *after_cr = raw[i] == b'\r';
        *input = &raw[i + 1..];
        Some(Part {
            bytes: &raw[..i],
            end: Some(raw[i]),
        })
    } else {
        *input = &[];
        Some(Part {
            bytes: raw,
            end: None,
        })
    }
}

/// The caller has checked a power-of-two event limit. Rounding explicitly keeps
/// irregular network fragment sizes from doubling the last allocation past it.
pub(crate) fn append(out: &mut Vec<u8>, bytes: &[u8]) {
    let needed = out.len() + bytes.len();
    if needed > out.capacity() {
        out.reserve_exact(needed.next_power_of_two().max(8) - out.len());
    }
    out.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_crlf_at_every_pair_of_boundaries_including_empty_slices() {
        let raw = "初\r\n\n次\r末\r\n\r\n半".as_bytes();
        for i in 0..=raw.len() {
            for j in i..=raw.len() {
                let mut cr = false;
                let mut bytes = Vec::new();
                for mut input in [&raw[..i], &raw[i..j], &raw[j..]] {
                    while let Some(part) = next(&mut input, &mut cr) {
                        append(&mut bytes, part.bytes);
                        if part.end.is_some() {
                            bytes.push(b'\n');
                        }
                    }
                }
                assert_eq!(bytes, "初\n\n次\n末\n\n半".as_bytes(), "{i}, {j}");
            }
        }
    }

    #[test]
    fn uneven_reads_never_raise_the_power_of_two_limit() {
        let mut bytes = Vec::new();
        for n in [3, 33333, 9999, 22201] {
            append(&mut bytes, &vec![5; n]);
            assert!(bytes.capacity() <= 65536);
        }
        assert_eq!(bytes.len(), 65536);
    }
}
