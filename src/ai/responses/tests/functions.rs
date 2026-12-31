use super::*;

const ARGS: &str = r#"{"city":"北\"京🌲"}"#;

fn declared(choice: Value) -> Option<Box<Tools>> {
    let request = json!({"model":"writer","input":"question","tool_choice":choice,"tools":[
        {"type":"function","name":"echo","description":"private-description",
            "parameters":{"properties":{"private-param":{}}}},
        {"type":"function","name":"other","parameters":{}}
    ]});
    Input::parse(&request).unwrap().into_tools()
}

fn item(args: &str) -> Value {
    json!({"type":"function_call","id":"private-fc","call_id":"private-call","name":"echo",
        "arguments":args,"private-field":"private-data"})
}

fn doc(args: &str) -> Value {
    let mut doc = answer();
    doc["tools"] = json!([{"type":"private-tool"}]);
    doc["output"] = json!([
        {"type":"reasoning","encrypted_content":"private-history"}, item(args)
    ]);
    doc
}

fn assert_local(result: &Value, args: &str, status: &str) {
    let id = result["id"]
        .as_str()
        .unwrap()
        .strip_prefix("resp_")
        .unwrap();
    assert_eq!(id.len(), 32);
    assert_eq!(
        result["output"][1],
        json!({
            "type":"function_call","id":format!("fc_{id}_1"),"call_id":format!("call_{id}_1"),
            "arguments":args,"name":"echo","status":status
        })
    );
    assert_eq!(
        result["tools"],
        json!([
            {"type":"function","name":"echo"},{"type":"function","name":"other"}
        ])
    );
    assert_eq!(result["parallel_tool_calls"], false);
    assert!(!result.to_string().contains("private"));
}

#[tokio::test]
async fn json_calls_use_the_request_policy_and_emit_local_handles() {
    let choice = json!({"type":"function","name":"echo"});
    let provider = || reply("application/json", Body::from(doc(ARGS).to_string()));
    let res = decode(&target(), provider(), false, declared(choice.clone()))
        .await
        .unwrap();
    let ReportedUsage(input, output) = *res.extensions().get().unwrap();
    assert_eq!((input, output), (5, 7));
    let bytes = to_bytes(res.into_body(), 4096).await.unwrap();
    let result: Value = serde_json::from_slice(&bytes).unwrap();
    assert_local(&result, ARGS, "completed");
    assert_eq!(result["tool_choice"], choice);
    for tools in [
        None,
        declared(json!("none")),
        declared(json!({"type":"function","name":"other"})),
    ] {
        assert!(decode(&target(), provider(), false, tools).await.is_err());
    }
}

#[test]
fn completed_call_requires_matching_singular_function_or_explicit_refusal() {
    let output = Output::new(&target(), declared(json!("required")));
    let check = |doc: &Value| output.project(doc, "completed").is_ok();
    for (key, value) in [
        ("id", json!(null)),
        ("call_id", json!("  ")),
        ("id", json!("a\nb")),
        ("call_id", json!("🌲".repeat(33))),
        ("arguments", json!({})),
        ("arguments", json!("[]")),
        ("arguments", json!("{")),
        ("status", json!("in_progress")),
        ("error", json!("private")),
        ("name", json!("undeclared")),
    ] {
        let mut response = doc(ARGS);
        response["output"][1][key] = value;
        assert!(!check(&response), "{key}");
    }
    let mut response = doc(ARGS);
    response["output"][1]["id"] = "🌲".repeat(32).into();
    assert!(check(&response));
    response["output"][0] = item(ARGS);
    assert!(!check(&response));
    let mut response = answer();
    assert!(!check(&response));
    for reason in ["", " ", "declined"] {
        response["output"][0]["content"][0] = json!({"type":"refusal","refusal":reason});
        assert_eq!(check(&response), reason == "declined");
    }
}

fn sequence(args: &str) -> Vec<Value> {
    vec![
        json!({"type":"response.output_item.added","output_index":1,"item":item("")}),
        json!({"type":"response.function_call_arguments.delta","output_index":1,"item_id":"private-fc","delta":""}),
        json!({"type":"response.function_call_arguments.delta","output_index":1,"item_id":"private-fc","delta":args}),
        json!({"type":"response.function_call_arguments.done","output_index":1,"item_id":"private-fc","arguments":args}),
        json!({"type":"response.output_item.done","output_index":1,"item":item(args)}),
        json!({"type":"response.completed","response":doc(args)}),
    ]
}

fn wire(events: &[Value]) -> Bytes {
    let mut output = "\u{feff}: ready\r\n\r\n".to_owned();
    for event in events {
        let kind = event["type"].as_str().unwrap();
        let line = event.to_string();
        output.push_str(&format!(
            "event: {kind}\r\ndata: {{\r\ndata: {}\r\n\r\n",
            &line[1..]
        ));
    }
    output.into()
}

async fn streamed(body: Body) -> Response {
    decode(
        &target(),
        reply("text/event-stream", body),
        true,
        declared(json!("required")),
    )
    .await
    .unwrap()
}

async fn collect(body: Body, content: bool) -> Vec<Value> {
    let response = streamed(body).await;
    let registry = Arc::new(crate::llm::Registry::default());
    let tracker = registry.translated("provider", &response);
    let bytes = to_bytes(response.into_body(), JSON_LIMIT).await.unwrap();
    assert_eq!(tracker.finish(200, 0, 0), Some((5, 7)));
    assert_eq!(
        registry.snapshot().unwrap()["firstContentSamples"],
        u64::from(content)
    );
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(!text.contains("private"));
    text.lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .map(|v| serde_json::from_str(v).unwrap())
        .collect()
}

#[tokio::test]
async fn one_byte_chunks_preserve_identifiers_arguments_and_one_terminal() {
    let mut events = sequence(ARGS);
    let mut second = events[2].clone();
    let (head, tail) = ARGS.split_at(ARGS.find('京').unwrap());
    events[2]["delta"] = head.into();
    second["delta"] = tail.into();
    events.insert(3, second);
    events.push(events[6].clone());
    let packets = wire(&events)
        .into_iter()
        .map(|b| Ok::<_, io::Error>(Bytes::from(vec![b])));
    let frames = collect(Body::from_stream(stream::iter(packets)), true).await;
    assert_eq!(frames.len(), 7);
    for (i, frame) in frames.iter().enumerate() {
        assert_eq!(frame["sequence_number"], i);
    }
    let result = &frames[6]["response"];
    assert_local(result, ARGS, "completed");
    assert_eq!(frames[5]["item"], result["output"][1]);
    assert_eq!(frames[0]["item"]["id"], frames[5]["item"]["id"]);
    assert_eq!(frames[0]["item"]["call_id"], frames[5]["item"]["call_id"]);
    assert_eq!(frames[0]["item"]["status"], "in_progress");
    for frame in &frames[1..5] {
        assert_eq!(frame["item_id"], frames[0]["item"]["id"]);
        assert_eq!(frame["output_index"], 1);
    }
    assert_eq!(frames[1]["delta"], "");
    assert_eq!(frames[2]["delta"], head);
    assert_eq!(frames[3]["delta"], tail);
    assert_eq!(frames[4]["name"], "echo");
    assert_eq!(frames[4]["arguments"], ARGS);
}

async fn interrupted(events: &[Value]) {
    let response = streamed(Body::from(wire(events))).await;
    let tracker = Arc::new(crate::llm::Registry::default()).translated("provider", &response);
    let err = to_bytes(response.into_body(), JSON_LIMIT)
        .await
        .unwrap_err();
    assert!(!err.to_string().contains("private"));
    assert_eq!(tracker.finish(200, 0, 0), None);
}

#[tokio::test]
async fn incomplete_tracks_partial_bytes_without_completing_the_call() {
    for args in ["", "{\"city\":\"松"] {
        let mut events = sequence(args);
        events.drain(3..5);
        events[3]["type"] = "response.incomplete".into();
        events[3]["response"]["status"] = "incomplete".into();
        let frames = collect(Body::from(wire(&events)), !args.is_empty()).await;
        assert_local(&frames[3]["response"], args, "incomplete");
        events[3]["response"]["output"][1]["status"] = "completed".into();
        interrupted(&events).await;
        events[3]["response"]["output"][1] = item("different");
        interrupted(&events).await;
    }
    for stage in ["completed", "in_progress", "incomplete"] {
        let mut events = sequence(ARGS);
        events[5]["type"] = "response.incomplete".into();
        events[5]["response"]["status"] = "incomplete".into();
        events[5]["response"]["output"][1]["status"] = stage.into();
        let frames = collect(Body::from(wire(&events)), true).await;
        assert_local(&frames[5]["response"], ARGS, "incomplete");
    }
}

#[tokio::test]
async fn snapshots_must_match_the_same_item_and_exact_decoded_argument_bytes() {
    let mut events = sequence(ARGS);
    interrupted(&events[5..]).await;
    for i in [0, 2, 3, 4, 5] {
        let removed = events.remove(i);
        interrupted(&events).await;
        events.insert(i, removed);
    }
    for i in [0, 3, 4] {
        events.insert(i, events[i].clone());
        interrupted(&events).await;
        events.remove(i);
    }
    for i in [0, 1, 2, 3, 4] {
        events[i].as_object_mut().unwrap().remove("output_index");
        interrupted(&events).await;
        events[i]["output_index"] = 1.into();
    }
    events[0]["item"]["status"] = "in_progress".into();
    let different = ARGS.replace('京', "平");
    for (pointer, value) in [
        ("/0/item/arguments", json!("{")),
        ("/0/item/status", json!("completed")),
        ("/1/output_index", json!(2)),
        ("/1/output_index", json!(u32::MAX as u64 + 1)),
        ("/2/item_id", json!("private-other")),
        ("/2/delta", json!(null)),
        ("/3/arguments", json!(different)),
        ("/4/item/arguments", json!(different)),
        ("/4/item/call_id", json!("different")),
        ("/5/response/output/1/arguments", json!(different)),
        ("/5/response/output/1/name", json!("other")),
        ("/5/response/output/1/id", json!("different")),
        ("/5/response/output", json!([])),
    ] {
        let mut altered = Value::Array(events.clone());
        *altered.pointer_mut(pointer).unwrap() = value;
        interrupted(altered.as_array().unwrap()).await;
    }
    events[3]["name"] = "other".into();
    interrupted(&events).await;
    interrupted(&sequence("[]")).await;
    let nested = format!(r#"{{"values":[{}0]}}"#, "0,".repeat(16_383));
    interrupted(&sequence(&nested)).await;
    let output = Output::new(&target(), declared(json!("required")));
    assert!(output.project(&doc(&nested), "completed").is_err());
}

#[tokio::test]
async fn message_indices_cannot_be_reused_for_a_function() {
    for (at, index) in [(0, 1), (0, 3), (1, 1), (5, 1)] {
        let mut events = sequence(ARGS);
        events.insert(
            at,
            json!({"type":"response.output_text.delta","output_index":index,"delta":"hi"}),
        );
        interrupted(&events).await;
    }
    let mut events = sequence(ARGS);
    events.insert(
        1,
        json!({
            "type":"response.output_text.delta", "output_index":0,
            "item_id":"private-fc", "delta":"mixed"
        }),
    );
    interrupted(&events).await;
}

#[tokio::test]
async fn arguments_limit_applies_to_cumulative_utf8_bytes_even_before_done() {
    let args = format!("{ARGS}{}", " ".repeat(tools::ARGUMENT_LIMIT - ARGS.len()));
    let mut events = sequence(&args);
    events[1]["delta"] = ARGS.into();
    events[2]["delta"] = args[ARGS.len()..].into();
    let frames = collect(Body::from(wire(&events)), true).await;
    assert_local(&frames[5]["response"], &args, "completed");
    events[2]["delta"] = format!("{}x", &args[ARGS.len()..]).into();
    let mut body = streamed(Body::from(wire(&events)))
        .await
        .into_body()
        .into_data_stream();
    assert!(body.next().await.unwrap().is_ok());
    assert!(body.next().await.unwrap().is_ok());
    assert!(body.next().await.unwrap().is_err());
}

#[tokio::test]
async fn dropping_mid_argument_releases_the_source_without_estimated_usage() {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let head = stream::once(async { Ok::<_, io::Error>(wire(&sequence("{")[..3])) });
    let pending = stream::once(async move {
        let _ = rx.await;
        Ok::<_, io::Error>(Bytes::new())
    });
    let response = streamed(Body::from_stream(head.chain(pending))).await;
    let tracker = Arc::new(crate::llm::Registry::default()).translated("provider", &response);
    let mut body = response.into_body().into_data_stream();
    for _ in 0..3 {
        timeout(Duration::from_secs(1), body.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    assert!(!tx.is_closed());
    drop(body);
    assert!(tx.is_closed());
    assert_eq!(tracker.finish(200, 0, 0), None);
}
