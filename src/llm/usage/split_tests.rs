use super::*;
use std::fmt::Write;

const CHUNKS: [usize; 4] = [1, 73, 1024, 16_384];

fn compare(events: &[&str], expected: Option<Pair>) {
    let mut direct = Observer::default();
    let mut wire = String::new();
    for event in events {
        direct.dispatch(Observer::parse(event.as_bytes()));
        write!(wire, "data: {event}\n\n").unwrap();
    }
    assert_eq!(direct.finish(true), expected);
    for width in std::iter::once(wire.len()).chain(CHUNKS) {
        let mut observer = Observer::default();
        for chunk in wire.as_bytes().chunks(width) {
            assert!(observer.feed(chunk, true), "width={width}");
        }
        assert_eq!(observer.finish(true), expected, "width={width}");
    }
}

#[test]
fn split_long_strings_preserve_fields_events_and_zero_counts() {
    let mut text = String::new();
    for n in 0..700 {
        write!(
            text,
            "第 {n} 段 🌲 在山间沿着河岸散步，温度为 {}°C。",
            n % 30
        )
        .unwrap();
    }
    let first = r#"{"type":"message_start","message":{"usage":{"input_tokens":7}}}"#;
    let end = r#""usage":{"output_tokens":0}}"#;
    let delta = format!(r#"{{"text":"{text} \"quoted\" \\ \u4e2d","type":"message_delta",{end}"#);
    compare(&[first, &delta], Some((7, 0)));

    // A long unknown type or key must not become a known identifier.
    let other = format!(r#"{{"type":"message_{text}delta",{end}"#);
    compare(&[first, &other], None);
    let key = format!(
        r#"{{"usage{text}":{{"input_tokens":9,"output_tokens":8}},"usageMetadata":{{"promptTokenCount":0,"candidatesTokenCount":6}}}}"#
    );
    compare(&[&key], Some((0, 6)));

    let nested = format!(
        r#"{{"response":{{"text":"{text}","us\u0061ge":{{"prompt_tokens":3,"completion_tokens":2}}}}}}"#
    );
    compare(&[&nested], Some((3, 2)));
}

#[test]
fn split_invalid_event_cannot_replace_the_last_complete_pair() {
    let first = r#"{"usage":{"input_tokens":4,"output_tokens":5}}"#;
    let text = "z".repeat(16_385);
    for invalid in ["\u{01}", r"\q", r"\u12", "\""] {
        let event = format!(
            r#"{{"type":"{text}{invalid}{text}","usage":{{"input_tokens":9,"output_tokens":9}}}}"#
        );
        compare(&[first, &event], Some((4, 5)));
    }
}

#[test]
fn split_invalid_utf8_keeps_the_original_parse_result() {
    let mut json = format!(
        r#"{{"type":"{}","usage":{{"input_tokens":7,"output_tokens":3}}}}"#,
        "x".repeat(32_768)
    )
    .into_bytes();
    for i in [1023, 16_383, 30_000] {
        json[i] = 0xff;
        let mut direct = Observer::default();
        direct.dispatch(Observer::parse(&json));
        let expected = direct.finish(true);
        for width in CHUNKS {
            let mut observer = Observer::default();
            assert!(observer.feed(b"data:", true));
            for part in json.chunks(width) {
                assert!(observer.feed(part, true));
            }
            assert!(observer.feed(b"\n\n", true));
            assert_eq!(observer.finish(true), expected, "i={i}, width={width}");
        }
        json[i] = b'x';
    }
}

#[test]
fn split_multiline_bom_and_comments_keep_event_boundaries() {
    let wire = "\u{feff}data: {\"usage\":{\r\n:note\r\ndata:\"input_tokens\":3,\rdata:\"output_tokens\":8}}\r\n\r\ndata:[DONE]\n\n";
    for split in 0..=wire.len() {
        let (a, b) = wire.as_bytes().split_at(split);
        let mut observer = Observer::default();
        assert!(observer.feed(a, true) && observer.feed(b, true));
        assert_eq!(observer.finish(true), Some((3, 8)), "split={split}");
    }
}

#[test]
fn split_limits_count_unmodified_event_and_stream_bytes() {
    let head = r#"data: {"text":""#;
    let tail = "\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}\n";
    // The data-line terminator counts toward DOCUMENT, the blank line does not.
    for size in [DOCUMENT - 1, DOCUMENT, DOCUMENT + 1] {
        let body = "x".repeat(size - head.len() - tail.len());
        let wire = format!("{head}{body}{tail}\n");
        for width in CHUNKS {
            let mut observer = Observer::default();
            let ok = wire
                .as_bytes()
                .chunks(width)
                .all(|b| observer.feed(b, true));
            assert_eq!(ok, size <= DOCUMENT, "size={size}, width={width}");
            assert_eq!(observer.finish(true), ok.then_some((1, 2)));
        }

        if size == DOCUMENT - 1 {
            assert_eq!(wire.len(), DOCUMENT);
            let mut observer = Observer::default();
            for _ in 0..STREAM / DOCUMENT {
                for chunk in wire.as_bytes().chunks(16_384) {
                    assert!(observer.feed(chunk, true));
                }
            }
            assert!(!observer.feed(b":", true));
        }
    }
}

#[test]
fn long_plain_text_has_small_scratch_for_any_network_read_size() {
    for text in ["a".repeat(60 * 1024), "松林🌲".repeat(6144)] {
        let event = format!(
            "\u{feff}data: {{\"text\":\"{text}\",\"usage\":{{\"input_tokens\":6,\"output_tokens\":1}}}}\r\n"
        );
        for width in [1, 73, 1024, 2047, 2048, 2049, 16_384, event.len()] {
            let mut observer = Observer::default();
            for chunk in event.as_bytes().chunks(width) {
                assert!(observer.feed(chunk, true));
                assert!(
                    observer.buffer.capacity() <= SSE_REUSE_LIMIT,
                    "width={width}"
                );
            }
            assert!(observer.feed(b"\r\n", true));
            assert_eq!(observer.buffer.capacity(), 0);
            assert_eq!(observer.finish(true), Some((6, 1)));
        }
    }
}

fn compare_readers(wire: &[u8], width: usize) {
    let (mut projection, mut raw) = (Observer::default(), Observer::default());
    for chunk in wire.chunks(width) {
        let allowed = raw.observe::<false>(chunk, true);
        assert_eq!(projection.feed(chunk, true), allowed);
        assert_eq!(projection.total, raw.total);
        assert_eq!(projection.event_len, raw.event_len);
        assert_eq!(projection.input, raw.input);
        assert_eq!(projection.pair, raw.pair);
        if !allowed {
            break;
        }
    }
    assert_eq!(projection.finish(true), raw.finish(true));
}

#[test]
fn projection_agrees_across_escape_and_invalid_utf8_boundaries() {
    // A quoted field crossing several logical blocks. Include both known
    // event tags and unobserved strings: serde treats malformed text in
    // unknown fields differently from a field it needs to deserialize.
    for field in ["type", "text"] {
        let header = format!("data: {{\"{field}\":\"");
        let end = b"\",\r\ndata:\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}\r\n\r\n";
        let mut event = vec![b'a'; 14_336];
        event[..header.len()].copy_from_slice(header.as_bytes());
        event.extend_from_slice(end);
        let mut wire = b"data:{\"usage\":{\"input_tokens\":9,\"output_tokens\":3}}\n\n".to_vec();
        let start = wire.len();
        wire.extend(event);
        for offset in [4094, 4095, 4096, 4097, 4127, 4128, 4129, 6111, 6112, 6113] {
            for marker in [
                br#"\""#.as_slice(),
                br#"\\"#,
                br#"\u4E2D"#,
                b"\xc3",
                b"\x80",
                b"\x00",
                b"\xf0\x9f\x8c\xb2",
                br#"\u0"#,
            ] {
                let window = start + offset..start + offset + marker.len();
                wire[window.clone()].copy_from_slice(marker);
                for width in [73, 2047, 8192, 16_384] {
                    compare_readers(&wire, width);
                }
                wire[window].fill(b'a');
            }
        }
    }
}

#[test]
fn long_lines_do_not_leak_quote_state_or_override_original_limits() {
    let text = "长文本🌲".repeat(4000);
    let wire = format!(
        "\u{feff}data: {{\"type\":\"message_start\",\"message\":{{\"usage\":{{\"input_tokens\":1}}}}}}\r\n\r\n:\"{text}\r\ndata: {{\"type\":\"message_delta\",\"text\":\"{text}\",\r\ndata: \"usage\":{{\"output_tokens\":3}}}}\r\n\r\ndata: {{\"unterminated\":\"{text}\n\ndata: \"{text}{text}"
    );
    // The comment and the event count against the same raw budget.
    for sample in [
        wire.clone(),
        wire.replace(&format!(":\"{text}\r\n"), ":\"ignored\r\n"),
    ] {
        for width in CHUNKS {
            compare_readers(sample.as_bytes(), width);
        }
    }
}

#[test]
fn short_escape_pairs_are_indivisible_even_at_trim_edges() {
    // Align a dense series of pairs with complete input blocks, then shift
    // isolated escape pairs across both retained edges of the second block.
    let head = r#"data:{"text":""#;
    let tail = "\",\"usage\":{\"input_tokens\":17,\"output_tokens\":0}}\n\n";
    let prefix = "a".repeat(2048 - head.len());
    for escape in [r#"\""#, r"\\", r"\/", r"\n", r"\t", r"\b", r"\r", r"\f"] {
        for shift in ["", "a"] {
            let line = format!("{head}{prefix}{shift}{}", escape.repeat(28 * 1024));
            let mut observer = Observer::default();
            for chunk in line.as_bytes().chunks(57) {
                assert!(observer.feed(chunk, true));
            }
            assert!(observer.buffer.capacity() <= SSE_REUSE_LIMIT);
            assert!(observer.feed(tail.as_bytes(), true));
            assert_eq!(observer.finish(true), Some((17, 0)));
            compare_readers(format!("{line}{tail}").as_bytes(), 2049);
        }
        for offset in [31, 32, 33, 2015, 2016, 2017, 2047, 2048] {
            let wire = format!(
                "{head}{prefix}{}{escape}{}{tail}",
                "b".repeat(offset),
                "c".repeat(4096)
            );
            compare_readers(wire.as_bytes(), 157);
        }
    }
}

#[test]
fn split_escape_keeps_invalid_bytes_and_unicode_sequences_for_serde() {
    for field in ["type", "more"] {
        let head = format!("data: {{\"{field}\":\"");
        let left = "a".repeat(4095 - head.len());
        let right = "文".repeat(4096);
        for rest in ["q", "u", "u0000", "uD800", "uD83C\\uDF32", "\u{1b}"] {
            let wire = format!(
                "{head}{left}\\{rest}{right}\",\"usage\":{{\"input_tokens\":9,\"output_tokens\":3}}}}\r\n\r\n"
            );
            for width in [57, 2047, 2048, 4095, 4096, 4097] {
                compare_readers(wire.as_bytes(), width);
            }
        }
    }
}
