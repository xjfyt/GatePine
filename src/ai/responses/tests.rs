use super::*;
use axum::body::Bytes;
use futures_util::{StreamExt, stream};
use std::{io, sync::Arc, time::Duration};

mod functions;

fn target() -> AiTarget {
    AiTarget {
        provider: "openai".into(),
        task: "responses".into(),
        alias: "writer".into(),
        model: "private-model".into(),
        ..Default::default()
    }
}

fn answer() -> Value {
    json!({"id":"private-id","object":"response","model":"private-model","status":"completed",
        "metadata":{"key":"private-metadata"},"instructions":"private-prompt","output":[
          {"type":"message","role":"assistant","id":"private-id","content":[
            {"type":"output_text","text":"你好","annotations":["private-link"]}]}],
        "usage":{"input_tokens":5,"output_tokens":7,"output_tokens_details":{"reasoning_tokens":2,"extra":"private-detail"}}})
}

fn reply(content: &str, body: Body) -> Response {
    Response::builder()
        .header(CONTENT_TYPE, content)
        .header("x-provider-id", "private-id")
        .body(body)
        .unwrap()
}

#[test]
fn request_is_explicit_and_stateless() {
    let input = json!({"model":"writer","input":[{"role":"system","content":"guide"},
        {"role":"user","type":"message","content":[{"type":"input_text","text":"ok"}]}],
        "instructions":"short","max_output_tokens":24,"stream":true,"top_p":1,"temperature":0.5});
    for (base, path) in [
        ("", "/v1/responses"),
        ("/", "/responses"),
        ("/deploy/v1", "/deploy/v1/responses"),
    ] {
        let (uri, body) = Input::parse(&input)
            .unwrap()
            .encode(&AiTarget {
                base_path: base.into(),
                ..target()
            })
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(uri, path);
        assert_eq!(wire["store"], false);
        assert_eq!(wire["model"], "private-model");
        assert_eq!(wire["input"], input["input"]);
    }
    for change in [
        json!({"input":[{"type":"item_reference","id":"a"}]}),
        json!({"input":[{"role":"user","content":[{"type":"input_image","image_url":"file"}]}]}),
        json!({"input":[{"role":"user","content":"question","id":"link"}]}),
        json!({"input":[]}),
        json!({"input":""}),
        json!({"stream":"true"}),
        json!({"temperature":3}),
        json!({"max_output_tokens":-1}),
        json!({"top_p":2}),
        json!({"store":true}),
        json!({"background":true}),
        json!({"conversation":"external"}),
        json!({"previous_response_id":"resp_id"}),
        json!({"tools":[{"type":"mcp"}]}),
        json!({"prompt":{"id":"prompt"}}),
        json!({"api_base":"other"}),
    ] {
        let mut altered = input.clone();
        altered
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert!(Input::parse(&altered).is_err());
    }
    for t in [
        AiTarget {
            provider: "gemini".into(),
            ..target()
        },
        AiTarget {
            task: String::new(),
            ..target()
        },
        AiTarget {
            alias: "different".into(),
            ..target()
        },
    ] {
        assert!(Input::parse(&input).unwrap().encode(&t).is_err());
    }
}

#[test]
fn allowed_formats_survive_reencoding_without_provider_or_storage_overrides() {
    for format in [
        json!({"type":"text"}),
        json!({"type":"json_object"}),
        json!({"type":"json_schema","name":"A_-9","schema":{"type":"object"}}),
        json!({"type":"json_schema","name":"x".repeat(64),"description":"🌲","strict":false,
            "schema":{"type":"object","properties":{"unknown":{"type":"number"}}}}),
        json!({"type":"json_schema","name":"answer","strict":true,
            "schema":{"$ref":"#/$defs/a","$defs":{"a":{"type":"object"}}}}),
    ] {
        let input = json!({"model":"writer","input":"JSON","stream":true,"store":false,
            "text":{"format":format}});
        let request = Input::parse(&input).unwrap();
        for model in ["private", "备用"] {
            let (_, bytes) = request
                .encode(&AiTarget {
                    model: model.into(),
                    ..target()
                })
                .unwrap();
            let mut wire: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(wire["model"], model);
            wire["model"] = "writer".into();
            assert_eq!(wire, input);
            let output = std::str::from_utf8(&bytes).unwrap();
            assert_eq!(output.matches("\"store\":").count(), 1);
            assert_eq!(output.matches("\"model\":").count(), 1);
        }
    }
}

#[test]
fn structured_format_rejects_unknown_fields_wrong_types_and_empty_schema() {
    for text in [
        json!(null),
        json!("text"),
        json!({}),
        json!({"format":null}),
        json!({"format":{"type":"text"},"verbosity":"low"}),
        json!({"format":{"type":"text","unknown":null}}),
        json!({"format":{"type":"json_object","strict":false}}),
        json!({"format":{"type":"json"}}),
        json!({"format":{"type":"json_schema","json_schema":{"name":"nested"}}}),
    ] {
        assert!(Input::parse(&json!({"model":"writer","input":"ok","text":text})).is_err());
    }
    for change in [
        json!({"name":""}),
        json!({"name":"a".repeat(65)}),
        json!({"name":"名"}),
        json!({"name":"with.space"}),
        json!({"name":false}),
        json!({"schema":null}),
        json!({"schema":{}}),
        json!({"schema":[]}),
        json!({"strict":"true"}),
        json!({"strict":null}),
        json!({"description":42}),
        json!({"extra":false}),
    ] {
        let mut format = json!({"type":"json_schema","name":"n","schema":{"type":"object"}});
        format
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert!(!output_format(&json!({"format":format})), "{change}");
    }
    for field in ["tools", "response_format", "stream_options", "tool_choice"] {
        let mut request =
            json!({"model":"writer","input":"ok","text":{"format":{"type":"json_object"}}});
        request[field] = Value::Null;
        assert!(Input::parse(&request).is_err(), "{field}");
    }
}

#[test]
fn format_limit_counts_only_compact_format_bytes_and_escaped_values() {
    let mut format = json!({"type":"json_schema","name":"n","schema":{"type":"object"},
        "description":"松🌲\n\t\"\\"});
    let remaining = FORMAT_LIMIT - serde_json::to_vec(&format).unwrap().len();
    let description = format["description"].as_str().unwrap().to_owned() + &"a".repeat(remaining);
    for extra in ["", "x"] {
        format["description"] = format!("{description}{extra}").into();
        let req = json!({"model":"writer","input":"long".repeat(32),"text":{"format":format}});
        let bytes = serde_json::to_vec_pretty(&req).unwrap();
        let reparsed = serde_json::from_slice(&bytes).unwrap();
        assert!(bytes.len() > FORMAT_LIMIT);
        assert_eq!(Input::parse(&reparsed).is_ok(), extra.is_empty());
    }
}

#[tokio::test]
async fn json_redacts_and_accounts_for_both_terminal_states() {
    for status in ["completed", "incomplete"] {
        let mut doc = answer();
        doc["status"] = status.into();
        doc["text"] = json!({"format":{"type":"json_schema","name":"private-format"}});
        let text = "{ \"answer\": \"你好\" }";
        doc["output"][0]["content"][0]["text"] = text.into();
        let response = reply(
            "application/json; charset=utf-8",
            Body::from(doc.to_string()),
        );
        let res = decode(&target(), response, false, None).await.unwrap();
        assert_eq!(res.headers()[CACHE_CONTROL], "no-store");
        assert!(!res.headers().contains_key("x-provider-id"));
        let ReportedUsage(a, b) = *res.extensions().get().unwrap();
        assert_eq!((a, b), (5, 7));
        let bytes = to_bytes(res.into_body(), 2048).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["model"], "writer");
        assert_eq!(value["output"][0]["content"][0]["text"], text);
        assert!(value.get("text").is_none());
        assert_eq!(value["usage"]["total_tokens"], 12);
        assert_eq!(value["status"], status);
        assert!(!value.to_string().contains("private"));
    }
}

#[tokio::test]
async fn malformed_responses_do_not_pass_through() {
    for (field, content) in [
        ("status", json!("failed")),
        ("error", json!({"message":"private"})),
        ("output", json!([{"type":"tool_call"}])),
        ("usage", json!({"input_tokens":"private"})),
    ] {
        let mut doc = answer();
        doc[field] = content;
        let response = reply("application/json", Body::from(doc.to_string()));
        assert!(decode(&target(), response, false, None).await.is_err());
    }
    for res in [
        reply("application/json", Body::from(vec![0; JSON_LIMIT + 1])),
        reply("text/event-stream", Body::empty()),
    ] {
        assert!(decode(&target(), res, false, None).await.is_err());
    }
}

async fn sse(body: Body) -> Response {
    decode(&target(), reply("text/event-stream", body), true, None)
        .await
        .unwrap()
}

#[tokio::test]
async fn split_events_keep_consistent_ids_alias_and_usage() {
    let mut start = answer();
    start["status"] = "in_progress".into();
    start["output"] = json!([]);
    let frames = [
        json!({"type":"response.created","response":start}),
        json!({"type":"response.output_text.delta","delta":"你好","item_id":"private-id"}),
        json!({"type":"response.completed","response":answer()}),
    ];
    let mut wire = "\u{feff}: ready\r\n\r\n".to_owned();
    for frame in frames {
        wire.push_str(&format!(
            "event: {}\r\ndata: {frame}\r\n\r\n",
            frame["type"].as_str().unwrap()
        ));
    }
    let chunks = wire
        .into_bytes()
        .into_iter()
        .map(|b| Ok::<_, io::Error>(Bytes::from(vec![b])));
    let response = sse(Body::from_stream(stream::iter(chunks))).await;
    let mut tracker =
        Arc::new(crate::llm::Registry::default()).start("provider", response.headers());
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    tracker.chunk(&bytes, Duration::ZERO);
    assert_eq!(tracker.finish(200, 0, 0), Some((5, 7)));
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(!text.contains("private") && !text.contains("[DONE]"));
    let events: Vec<Value> = text
        .lines()
        .filter_map(|s| s.strip_prefix("data: "))
        .map(|v| serde_json::from_str(v).unwrap())
        .collect();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["response"]["id"], events[2]["response"]["id"]);
    assert_eq!(
        events[1]["item_id"],
        events[2]["response"]["output"][0]["id"]
    );
    assert_eq!(events[2]["response"]["model"], "writer");
    assert_eq!(events[1]["delta"], "你好");
}

#[tokio::test]
async fn unexpected_stream_termination_errors_and_limits_interrupt_the_body() {
    for bad in [
        "data: [DONE]\n\n".to_owned(),
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n".into(),
        "data: {\"type\":\"response.failed\",\"message\":\"private\"}\n\n".into(),
        "event: error\ndata: private\n\n".into(),
        format!("data: {}\n\n", "x".repeat(256 * 1024)),
    ] {
        let body = sse(Body::from(bad)).await.into_body();
        let err = to_bytes(body, JSON_LIMIT).await.unwrap_err();
        assert!(!err.to_string().contains("private"));
    }
}

#[tokio::test]
async fn consumer_cancellation_drops_the_live_upstream() {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let first = stream::once(async {
        Ok::<_, io::Error>(Bytes::from_static(
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\n",
        ))
    });
    let rest = stream::once(async move {
        let _ = rx.await;
        Ok::<_, io::Error>(Bytes::new())
    });
    let mut body = sse(Body::from_stream(first.chain(rest)))
        .await
        .into_body()
        .into_data_stream();
    timeout(Duration::from_secs(1), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!tx.is_closed());
    drop(body);
    assert!(tx.is_closed());
}

#[tokio::test]
async fn item_part_refusal_and_incomplete_terminal_share_local_identity() {
    let refusal = json!({"type":"refusal","refusal":"no","extra":"private-field"});
    let item = json!({"type":"message","id":"private-item","role":"assistant","content":[refusal]});
    let mut end = answer();
    end["status"] = "incomplete".into();
    end["output"] = json!([item]);
    end["incomplete_details"] = json!({"reason":"content_filter","message":"private-error"});
    let wire = [
        json!({"type":"response.output_item.added","item":item}),
        json!({"type":"response.content_part.added","part":refusal}),
        json!({"type":"response.refusal.delta","delta":"no"}),
        json!({"type":"response.refusal.done","refusal":"no"}),
        json!({"type":"response.content_part.done","part":refusal}),
        json!({"type":"response.output_item.done","item":item}),
        json!({"type":"response.incomplete","response":end}),
        json!({"type":"error","message":"private-error"}),
    ]
    .map(|frame| format!("data: {frame}\n\n"))
    .concat();
    let response = sse(Body::from(wire)).await;
    let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(!text.contains("private"));
    let events: Vec<Value> = text
        .lines()
        .filter_map(|s| s.strip_prefix("data: "))
        .map(|v| serde_json::from_str(v).unwrap())
        .collect();
    assert_eq!(events.len(), 7);
    assert_eq!(events[0]["item"]["id"], events[2]["item_id"]);
    assert_eq!(
        events[6]["response"]["output"][0]["id"],
        events[5]["item"]["id"]
    );
    assert_eq!(
        events[6]["response"]["incomplete_details"]["reason"],
        "content_filter"
    );
}

#[tokio::test]
async fn translated_terminal_usage_is_independent_of_the_passive_observer_limit() {
    let mut end = answer();
    end["output"][0]["content"][0]["text"] = "x".repeat(96 * 1024).into();
    let event = json!({"type":"response.completed","response":end});
    let s = sse(Body::from(format!("data: {event}\n\n"))).await;
    let registry = std::sync::Arc::new(crate::llm::Registry::default());
    let tracker = registry.translated("origin", &s);
    assert!(to_bytes(s.into_body(), 256 * 1024).await.unwrap().len() > 64 * 1024);
    assert_eq!(tracker.finish(200, 0, 0), Some((5, 7)));
    assert_eq!(registry.snapshot().unwrap()["firstContentSamples"], 0);
}

#[tokio::test]
async fn first_content_uses_only_nonempty_text_deltas_and_not_terminal_replays() {
    for text in ["", "松"] {
        let wire = [
            json!({"type":"response.refusal.delta","delta":"no"}),
            json!({"type":"response.output_text.delta","delta":text}),
            json!({"type":"response.output_text.delta","delta":text}),
            json!({"type":"response.output_text.done","text":"done"}),
            json!({"type":"response.completed","response":answer()}),
        ]
        .map(|event| format!("data: {event}\n\n"))
        .concat();
        let response = sse(Body::from(wire)).await;
        let registry = Arc::new(crate::llm::Registry::default());
        let tracker = registry.translated("origin", &response);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(tracker.finish(200, 0, bytes.len() as u64), Some((5, 7)));
        let view = registry.snapshot().unwrap();
        assert_eq!(view["firstContentSamples"], u64::from(!text.is_empty()));
        assert_eq!(view["firstContentMs"].is_null(), text.is_empty());
    }
}
