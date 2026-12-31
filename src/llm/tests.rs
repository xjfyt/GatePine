use super::*;

fn headers(mime: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, mime.parse().unwrap());
    headers
}

fn send(reg: &Arc<Registry>, id: &str, headers: &HeaderMap, body: &[u8], status: u16) {
    let mut tracker = reg.start(id, headers);
    tracker.chunk(&[], Duration::ZERO);
    for (i, chunk) in body.chunks(3).enumerate() {
        tracker.chunk(chunk, Duration::from_millis(7 + i as u64));
    }
    tracker.finish(status, 12, body.len() as u64);
}

const JSON: &str = "application/json; charset=utf-8";
const SSE: &str = "Text/Event-Stream; charset=utf-8";
const BODY: &[u8] = br#"{"message":{"content":"private question"},"usage":{"prompt_tokens":20,"completion_tokens":5}}"#;

#[test]
fn idle_hidden_and_fragmented_json_aggregates_only_reported_pairs() {
    let reg = Arc::new(Registry::default());
    assert!(reg.snapshot().is_none());
    send(&reg, "alpha", &headers(JSON), BODY, 200);
    send(
        &reg,
        "alpha",
        &headers(JSON),
        br#"{"usage":{"prompt_tokens":22}}"#,
        200,
    );
    send(
        &reg,
        "beta",
        &headers("application/x-vendor+json"),
        br#"{"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":7}}"#,
        200,
    );
    send(&reg, "beta", &headers(JSON), b"", 204);
    let stats = reg.snapshot().unwrap();
    assert_eq!(stats["requests"], 4);
    assert_eq!(stats["bytesIn"], 48);
    assert_eq!(stats["usageSamples"], 2);
    assert_eq!(stats["inputTokens"], 24);
    assert_eq!(stats["outputTokens"], 12);
    assert_eq!(stats["services"][0]["id"], "alpha");
    assert_eq!(stats["services"][1]["inputTokens"], 4);
    assert_eq!(stats["firstByteMs"], 7.0);
    assert!(!stats.to_string().contains("private question"));
}

#[test]
fn sse_crlf_comments_multiline_and_cumulative_terminal_events() {
    let input = concat!(
        ": ping\r\n\r\n",
        "data: {\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":5}}\r\n\r\n",
        "event: response.completed\r\ndata: {\"type\":\"response.completed\",\r\n",
        "data:{\"response\":0}\r\n\r\n", // malformed event is ignored
        "data: {\"type\":\"response.completed\",\r\n",
        "data: \"response\":{\"usage\":{\"input_tokens\":2,\"output_tokens\":10}}}\r\n\r\n",
        "data: [DONE]\r\n\r\n",
    );
    for size in [1, 2, 3, 9, 1000] {
        let reg = Arc::new(Registry::default());
        let mut tracker = reg.start("chat", &headers(SSE));
        for part in input.as_bytes().chunks(size) {
            tracker.chunk(part, Duration::from_micros(250));
        }
        tracker.finish(200, 4, input.len() as u64);
        let stats = reg.snapshot().unwrap();
        assert_eq!(stats["streams"], 1);
        assert_eq!(stats["usageSamples"], 1);
        assert_eq!(stats["firstByteMs"], 0.25);
        assert_eq!(stats["bytesOut"], input.len());
        assert_eq!(stats["inputTokens"], 2);
        assert_eq!(stats["outputTokens"], 10);
    }
}

#[test]
fn anthropic_split_usage_uses_last_output_and_ignores_initial_estimate() {
    let reg = Arc::new(Registry::default());
    let start = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":21,\"output_tokens\":1}}}\n\n";
    send(&reg, "claude", &headers(SSE), start.as_bytes(), 200);
    let complete = format!(
        "{start}data: {{\"type\":\"message_delta\",\"usage\":{{\"output_tokens\":3}}}}\n\ndata: {{\"type\":\"message_delta\",\"usage\":{{\"output_tokens\":5}}}}\n\n"
    );
    send(&reg, "claude", &headers(SSE), complete.as_bytes(), 200);
    let stats = reg.snapshot().unwrap();
    assert_eq!(stats["streams"], 2);
    assert_eq!(stats["usageSamples"], 1);
    assert_eq!(stats["inputTokens"], 21);
    assert_eq!(stats["outputTokens"], 5);
}

#[test]
fn unsupported_compressed_malformed_and_failed_responses_only_count_traffic() {
    let reg = Arc::new(Registry::default());
    let mut encoded = headers(JSON);
    encoded.insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
    send(&reg, "test", &encoded, BODY, 200);
    send(&reg, "test", &headers("text/html"), BODY, 200);
    send(
        &reg,
        "test",
        &headers(JSON),
        br#"{"usage":{"input_tokens":0,"output_tokens":-1}}"#,
        200,
    );
    send(&reg, "test", &headers(JSON), BODY, 502);
    let stats = reg.snapshot().unwrap();
    assert_eq!(stats["requests"], 4);
    assert_eq!(stats["errors"], 1);
    assert_eq!(stats["usageSamples"], 0);
    assert_eq!(stats["firstByteMs"], 7.0);
}

#[test]
fn parsing_budgets_skip_usage_and_release_observers() {
    let reg = Arc::new(Registry::default());
    let busy: Vec<_> = (0..OBSERVERS)
        .map(|_| reg.start("a", &headers(SSE)))
        .collect();
    send(&reg, "a", &headers(JSON), BODY, 200);
    drop(busy);
    let mut huge = reg.start("a", &headers(JSON));
    huge.chunk(BODY, Duration::ZERO);
    huge.chunk(&vec![b' '; usage::DOCUMENT], Duration::ZERO);
    assert_eq!(reg.slots.0.available_permits(), OBSERVERS);
    huge.finish(200, 0, 1);
    let mut stream = reg.start("a", &headers(SSE));
    stream.chunk(
        b"data: {\"usage\":{\"input_tokens\":3,\"output_tokens\":7}}\n\n",
        Duration::ZERO,
    );
    stream.chunk(&vec![b'x'; usage::DOCUMENT + 1], Duration::ZERO);
    assert_eq!(reg.slots.0.available_permits(), OBSERVERS);
    stream.finish(200, 0, 2);
    let mut observer = usage::Observer::default();
    assert!(!observer.feed(&vec![0; usage::STREAM + 1], true));
    assert_eq!(reg.snapshot().unwrap()["usageSamples"], 0);
    send(&reg, "a", &headers(JSON), BODY, 200);
    assert_eq!(reg.snapshot().unwrap()["usageSamples"], 1);
}

#[test]
fn service_cardinality_is_bounded_and_empty_body_has_no_first_byte() {
    let reg = Arc::new(Registry::default());
    for i in 0..SERVICES + 10 {
        send(&reg, &format!("s{i}"), &headers(JSON), &[], 204);
    }
    let stats = reg.snapshot().unwrap();
    let rows = stats["services"].as_array().unwrap();
    assert_eq!(rows.len(), SERVICES + 1);
    assert_eq!(
        rows.iter().find(|v| v["id"] == OTHER).unwrap()["requests"],
        10
    );
    assert!(stats["firstByteMs"].is_null());
}

#[test]
fn live_stream_watermark_is_global_even_when_service_peaks_do_not_overlap() {
    let reg = Arc::new(Registry::default());
    let first = reg.start("alpha", &headers(SSE));
    let live = reg.snapshot().unwrap();
    assert_eq!(live["requests"], 0);
    assert_eq!(live["activeStreams"], 1);
    assert_eq!(live["services"][0]["activeStreams"], 1);
    for key in [
        "usageCoverage",
        "firstByteMs",
        "firstContentMs",
        "firstContentP50Ms",
        "firstContentP95Ms",
        "durationP50Ms",
        "durationP95Ms",
    ] {
        assert!(live.get(key).unwrap().is_null(), "{key}");
    }
    let second = reg.start("alpha", &headers(SSE));
    assert_eq!(reg.snapshot().unwrap()["peakStreams"], 2);
    first.finish(200, 0, 0);
    second.finish_with_reason(499, 0, 10, "cancelled");
    let third = reg.start("beta", &headers(SSE));
    let fourth = reg.start("beta", &headers(SSE));
    third.finish_with_reason(499, 0, 0, "upstream");
    fourth.finish_with_reason(502, 0, 10, "stream_error");
    drop(reg.start("beta", &headers(SSE)));
    let row = reg.snapshot().unwrap();
    assert_eq!(row["requests"], 5);
    assert_eq!(row["streams"], 5);
    assert_eq!(row["peakStreams"], 2);
    assert_eq!(row["activeStreams"], 0);
    assert_eq!(row["completedStreams"], 1);
    assert_eq!(row["cancelledStreams"], 2);
    assert_eq!(row["failedStreams"], 2);
    assert_eq!(row["usageUnknown"], 5);
    assert_eq!(row["usageCoverage"], 0.0);
    for service in row["services"].as_array().unwrap() {
        assert_eq!(service["activeStreams"], 0);
        assert_eq!(service["peakStreams"], 2);
    }
}

#[test]
fn translated_content_is_independent_of_first_byte_and_terminal_usage() {
    let reg = Arc::new(Registry::default());
    let mut response = axum::response::Response::default();
    *response.headers_mut() = headers(SSE);
    let signals = StreamUsage::default();
    response.extensions_mut().insert(signals.clone());
    let start = Instant::now() - Duration::from_millis(100);
    let mut tracker = reg.translated("origin", &response).started_at(start);
    tracker.chunk(b": ping\n\n", Duration::from_millis(2));
    signals
        .0
        .content
        .set(start + Duration::from_millis(42))
        .unwrap();
    signals.mark_content();
    signals.finish(ReportedUsage(0, 0));
    signals.finish(ReportedUsage(7, 4));
    assert_eq!(tracker.finish(200, 0, 12), Some((0, 0)));
    let row = reg.snapshot().unwrap();
    assert_eq!(row["firstByteMs"], 2.0);
    assert_eq!(row["firstContentSamples"], 1);
    assert_eq!(row["firstContentMs"], 42.0);
    assert_eq!(row["firstContentP50Ms"], 42.0);
    assert_eq!(row["firstContentP95Ms"], 42.0);
    assert!(row["durationP95Ms"].as_f64().unwrap() >= 100.0);
    assert_eq!(row["usageSamples"], 1);
    assert_eq!(row["usageUnknown"], 0);
    assert_eq!(row["usageCoverage"], 1.0);

    let second = StreamUsage::default();
    response.extensions_mut().insert(second.clone());
    let cancelled = reg.translated("origin", &response);
    second.mark_content();
    second.finish(ReportedUsage(100, 5));
    assert_eq!(cancelled.finish_with_reason(499, 1, 10, "cancelled"), None);
    let row = reg.snapshot().unwrap();
    assert_eq!(row["firstContentSamples"], 2);
    assert_eq!(row["usageSamples"], 1);
    assert_eq!(row["usageUnknown"], 1);
    assert_eq!(row["usageCoverage"], 0.5);
    assert_eq!(row["inputTokens"], 0);
    assert_eq!(row["outputTokens"], 0);
}

#[test]
fn passive_streams_empty_ai_streams_and_non_streaming_json_have_no_content_sample() {
    let reg = Arc::new(Registry::default());
    send(&reg, "origin", &headers(JSON), BODY, 200);
    send(
        &reg,
        "origin",
        &headers(SSE),
        b"data: {\"text\":\"output\"}\n\n",
        200,
    );
    let mut response = axum::response::Response::default();
    *response.headers_mut() = headers(SSE);
    response.extensions_mut().insert(StreamUsage::default());
    let mut stream = reg.translated("origin", &response);
    stream.chunk(b"data: [DONE]\n\n", Duration::from_millis(9));
    stream.finish(200, 0, 14);
    let row = reg.snapshot().unwrap();
    assert_eq!(row["firstContentSamples"], 0);
    assert!(row["firstContentMs"].is_null());
    assert!(row["firstContentP50Ms"].is_null());
    assert!(row["firstContentP95Ms"].is_null());
    assert_eq!(row["usageSamples"], 1);
    assert_eq!(row["usageUnknown"], 2);
    assert_eq!(row["streams"], 2);
    assert_eq!(row["requests"], 3);
}

#[test]
fn percentile_rank_uses_ceiling_and_keeps_multi_minute_streams() {
    let mut distribution = Latency::default();
    assert_eq!(distribution.percentile_ms(50), None);
    for ms in [1; 9]
        .into_iter()
        .chain([2, 5, 5, 5, 5, 5, 5, 5, 5, 121_000, 3_600_000])
    {
        distribution.observe(Duration::from_millis(ms));
    }
    assert_eq!(distribution.samples, 20);
    assert_eq!(distribution.percentile_ms(50), Some(2.0));
    assert_eq!(distribution.percentile_ms(95), Some(180_000.0));
    assert_eq!(distribution.percentile_ms(99), Some(3_600_000.0));
    let mut sub_ms = Latency::default();
    sub_ms.observe(Duration::from_micros(91));
    assert_eq!(sub_ms.percentile_ms(95), Some(0.091));
}

#[test]
fn live_streams_in_the_overflow_bucket_close_without_creating_new_labels() {
    let reg = Arc::new(Registry::default());
    for i in 0..SERVICES {
        send(&reg, &format!("s{i}"), &headers(JSON), &[], 204);
    }
    let first = reg.start("extra", &headers(SSE));
    let second = reg.start("extra-2", &headers(SSE));
    let overflow = |stats: Value| {
        let services = stats["services"].as_array().unwrap();
        assert_eq!(services.len(), SERVICES + 1);
        services.iter().find(|s| s["id"] == OTHER).unwrap().clone()
    };
    assert_eq!(overflow(reg.snapshot().unwrap())["activeStreams"], 2);
    first.finish(200, 0, 1);
    second.finish_with_reason(504, 0, 2, "idle_timeout");
    let row = overflow(reg.snapshot().unwrap());
    assert_eq!(row["activeStreams"], 0);
    assert_eq!(row["peakStreams"], 2);
    assert_eq!(row["completedStreams"], 1);
    assert_eq!(row["failedStreams"], 1);
}
