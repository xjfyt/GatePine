use super::*;
use axum::body::Bytes;
use futures_util::{StreamExt, stream};
use std::{convert::Infallible, sync::Arc};

fn target(provider: &str) -> AiTarget {
    AiTarget {
        alias: "shared".into(),
        provider: provider.into(),
        model: "internal".into(),
        ..Default::default()
    }
}

fn supply(ty: &str, body: impl Into<Body>) -> Response {
    Response::builder()
        .header(CONTENT_TYPE, ty)
        .header("set-cookie", "ignore=test")
        .header("x-request-id", "private")
        .body(body.into())
        .unwrap()
}

#[test]
fn deployment_controls_path_and_model() {
    let input = json!({"messages":[{"role":"user","content":"hello"}],"model":"shared"});
    let mut t = target("openai");
    for (base, expected) in [
        ("", "/v1/chat/completions"),
        ("/", "/chat/completions"),
        ("/compat/v1", "/compat/v1/chat/completions"),
    ] {
        t.base_path = base.into();
        let (path, bytes) = encode(&t, &input, false, false).unwrap();
        assert_eq!(path, expected);
        let sent: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(sent["model"], "internal");
        assert_eq!(sent["messages"], input["messages"]);
    }
    assert_eq!(input["model"], "shared");
    assert!(encode(&t, &json!({"api_base":"not allowed"}), false, false).is_err());
    assert!(encode(&t, &input, true, true).is_err());
    assert!(encode(&target("anthropic"), &input, true, false).is_err());
    assert_eq!(
        encode(&target("anthropic"), &input, false, false)
            .unwrap()
            .0,
        "/v1/messages"
    );
    assert_eq!(
        encode(&target("gemini"), &input, false, true).unwrap().0,
        "/v1beta/models/internal:streamGenerateContent?alt=sse"
    );
}

#[tokio::test]
async fn response_is_scoped_to_api_fields() {
    let input = json!({
        "id":"test","model":"internal","authorization":"private",
        "choices":[{"headers":{"key":"private"},"message":{"role":"assistant",
            "reasoning_content":"steps","content":"answer","auth":"private"}}],
        "usage":{"prompt_tokens":9,"completion_tokens":2,"secret":"private"}
    });
    let upstream = supply("Application/JSON; charset=utf-8", input.to_string());
    let converted = decode(&target("openai"), upstream, false, false)
        .await
        .unwrap();
    let usage = converted
        .extensions()
        .get::<crate::llm::ReportedUsage>()
        .unwrap();
    assert_eq!((usage.0, usage.1), (9, 2));
    assert_eq!(converted.headers()[CACHE_CONTROL], "no-store");
    assert!(!converted.headers().contains_key("set-cookie"));
    assert!(!converted.headers().contains_key("x-request-id"));
    let raw = to_bytes(converted.into_body(), JSON_LIMIT).await.unwrap();
    assert!(!std::str::from_utf8(&raw).unwrap().contains("private"));
    let value: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(value["model"], "shared");
    assert_eq!(value["choices"][0]["message"]["reasoning_content"], "steps");
    assert_eq!(value["choices"][0]["message"]["content"], "answer");
}

#[tokio::test]
async fn embedding_reports_input_only_even_for_large_vectors() {
    let input = json!({"data":[{"embedding":"a".repeat(80_000)}],
        "usage":{"prompt_tokens":11, "total_tokens":11}});
    let upstream = supply(JSON, input.to_string());
    let out = decode(&target("openai"), upstream, true, false)
        .await
        .unwrap();
    let pair = out.extensions().get::<crate::llm::ReportedUsage>().unwrap();
    assert_eq!((pair.0, pair.1), (11, 0));
    let raw = to_bytes(out.into_body(), JSON_LIMIT).await.unwrap();
    let value: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(value["object"], "list");
    assert_eq!(value["usage"], input["usage"]);
    assert_eq!(value["data"][0]["object"], "embedding");
    assert_eq!(value["model"], "shared");
}

#[tokio::test]
async fn malformed_wrong_type_oversized_and_error_responses_are_rejected() {
    for upstream in [
        supply(JSON, r#"{"error":{"message":"private"}}"#),
        supply(JSON, r#"{"choices":[{"message":null}]}"#),
        supply(JSON, vec![b' '; JSON_LIMIT + 1]),
        supply(JSON, ",".repeat(262_145)),
        supply(SSE, "stream"),
        Response::builder()
            .status(503)
            .header(CONTENT_TYPE, JSON)
            .body(Body::empty())
            .unwrap(),
        Response::builder()
            .header(CONTENT_TYPE, JSON)
            .header(CONTENT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap(),
    ] {
        assert!(
            decode(&target("openai"), upstream, false, false)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn fragmented_stream_joins_data_lines_and_maps_chunks_without_reordering() {
    let input = "\u{feff}: hello\r\n\r\ndata: {\"choices\":\r\ndata: [{\"delta\":{\"content\":\"松\"}}],\"model\":\"internal\"}\r\n\r\n\
        data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1}}\r\r\
        data: [DONE]\n\ndata: trailing\n\n";
    let upstream = Body::from_stream(stream::iter(
        input
            .bytes()
            .map(|b| Ok::<_, Infallible>(Bytes::from(vec![b]))),
    ));
    let mut out = sse::translate(upstream, &target("openai"), Default::default())
        .unwrap()
        .into_data_stream();
    let read = |bytes: Bytes| -> Value {
        serde_json::from_slice(bytes.strip_prefix(b"data: ").unwrap()).unwrap()
    };
    let first = read(out.next().await.unwrap().unwrap());
    assert_eq!(first["model"], "shared");
    assert_eq!(first["choices"][0]["delta"]["content"], "松");
    assert_eq!(first["object"], "chat.completion.chunk");
    let usage = read(out.next().await.unwrap().unwrap());
    assert_eq!(usage["id"], first["id"]);
    assert_eq!(usage["usage"]["completion_tokens"], 1);
    assert_eq!(out.next().await.unwrap().unwrap(), "data: [DONE]\n\n");
    assert!(out.next().await.is_none());
}

#[tokio::test]
async fn stream_failures_are_opaque_and_never_emit_success_marker() {
    for data in [
        "data: {\"error\":{\"message\":\"private\"}}\n\n".to_owned(),
        "event: error\ndata: private\n\n".to_owned(),
        "data: {\"choices\":[{\"delta\":{}}]}\n\n".to_owned(),
        "data: [DONE]\n\n".to_owned(),
        "data: {broken}\n\n".to_owned(),
        format!(": {}\n\n", "x".repeat(256 * 1024)),
    ] {
        let body = sse::translate(Body::from(data), &target("openai"), Default::default()).unwrap();
        let err = to_bytes(body, JSON_LIMIT).await.unwrap_err();
        assert_eq!(err.to_string(), "AI stream interrupted");
    }
}

#[tokio::test]
async fn sse_is_lazy_and_dropping_early_releases_upstream() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let guard = Arc::new(AtomicUsize::new(0));
    let held = guard.clone();
    let upstream = stream::poll_fn(move |_| {
        held.fetch_add(1, Ordering::Relaxed);
        std::task::Poll::Ready(Some(Ok::<_, Infallible>(Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"next\"}}]}\n\n",
        ))))
    });
    let body = sse::translate(
        Body::from_stream(upstream),
        &target("openai"),
        Default::default(),
    )
    .unwrap();
    let mut output = body.into_data_stream();
    assert_eq!(Arc::strong_count(&guard), 2);
    assert_eq!(guard.load(Ordering::Relaxed), 0);
    assert!(output.next().await.unwrap().is_ok());
    assert_eq!(guard.load(Ordering::Relaxed), 1);
    drop(output);
    assert_eq!(Arc::strong_count(&guard), 1);
}

#[tokio::test]
async fn chat_first_content_requires_text_or_tool_arguments() {
    for (delta, expected) in [
        (json!({"role":"assistant","content":""}), false),
        (json!({"reasoning_content":"analysis"}), false),
        (json!({"refusal":"declined"}), false),
        (
            json!({"tool_calls":[{"function":{"name":"lookup","arguments":""}}]}),
            false,
        ),
        (json!({"content":"松"}), true),
        (json!({"tool_calls":[{"function":{"arguments":"{"}}]}), true),
        (json!({"function_call":{"arguments":"}"}}), true),
    ] {
        let frame = json!({"choices":[{"delta":{}},{"delta":delta}]});
        let usage = json!({"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":2}});
        let wire = format!(
            ": keepalive\n\ndata: {frame}\n\ndata: {frame}\n\ndata: {usage}\n\ndata: [DONE]\n\n"
        );
        let response = decode(&target("openai"), supply(SSE, wire), false, true)
            .await
            .unwrap();
        let registry = Arc::new(crate::llm::Registry::default());
        let tracker = registry.translated("origin", &response);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(tracker.finish(200, 0, bytes.len() as u64), Some((1, 2)));
        let view = registry.snapshot().unwrap();
        assert_eq!(view["firstContentSamples"], u64::from(expected));
        assert_eq!(view["firstContentMs"].is_number(), expected);
    }
}

#[tokio::test]
async fn messages_uses_only_the_last_cumulative_usage_and_requires_message_stop() {
    let events = [
        json!({"type":"message_start","message":{"usage":{"input_tokens":4,"cache_read_input_tokens":3}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","name":"lookup","id":"a","input":{}}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}),
        json!({"type":"ping"}),
        json!({"type":"message_delta","delta":{},"usage":{"output_tokens":5}}),
    ].map(|v| format!("data: {v}\n\n")).concat();
    for complete in [false, true] {
        let mut wire = events.clone();
        if complete {
            wire.push_str("data: {\"type\":\"message_stop\"}\n\ndata: ignored\n\n");
        }
        let response = decode(&target("anthropic"), supply(SSE, wire), false, true)
            .await
            .unwrap();
        let registry = Arc::new(crate::llm::Registry::default());
        let tracker = registry.translated("origin", &response);
        let body = to_bytes(response.into_body(), 4096).await;
        if complete {
            let bytes = body.unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert_eq!(text.matches("\"finish_reason\":\"tool_calls\"").count(), 1);
            assert_eq!(text.matches("\"completion_tokens\":5").count(), 1);
            assert!(text.ends_with("data: [DONE]\n\n"));
            assert_eq!(tracker.finish(200, 0, bytes.len() as u64), Some((7, 5)));
        } else {
            assert!(body.is_err());
            assert_eq!(tracker.finish(502, 0, 0), None);
        }
        // A generated empty tool object does not count as provider output.
        assert_eq!(registry.snapshot().unwrap()["firstContentSamples"], 0);
    }
}

#[tokio::test]
async fn translated_usage_survives_large_events_and_ignores_interrupted_streams() {
    let registry = Arc::new(crate::llm::Registry::default());
    let first = json!({"choices":[{"delta":{"content":"a".repeat(96*1024)},"index":0}],"usage":{"prompt_tokens":9,"completion_tokens":2}});
    let last = json!({"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":4}});
    for (suffix, expected) in [("data: [DONE]\n\n", Some((9, 4))), ("", None)] {
        let wire = format!("data: {first}\n\ndata: {last}\n\n{suffix}");
        let res = decode(
            &target("openai"),
            supply(SSE, Body::from(wire)),
            false,
            true,
        )
        .await
        .unwrap();
        let tracker = registry.translated("origin", &res);
        let complete = to_bytes(res.into_body(), 256 * 1024).await.is_ok();
        assert_eq!(complete, expected.is_some());
        assert_eq!(tracker.finish(200, 0, 0), expected);
    }
}
