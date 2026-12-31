use super::super::{AiTarget, Input};
use super::*;

fn declaration(name: &str) -> Value {
    json!({"type":"function", "name":name, "description":"private", "parameters":{}, "strict":false})
}

fn request() -> Value {
    json!({"model":"writer", "input":"ok", "tools":[declaration("read"), declaration("write")]})
}

fn wire(request: &Input<'_>) -> Value {
    let target = AiTarget {
        provider: "openai".into(),
        task: "responses".into(),
        model: "upstream".into(),
        alias: "writer".into(),
        ..Default::default()
    };
    let (_, body) = request.encode(&target).unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[test]
fn explicit_choices_bind_to_this_request_without_returning_definitions() {
    let named = json!({"type":"function","name":"read"});
    for (choice, required, allowed) in [
        (json!("auto"), false, [true, true]),
        (json!("required"), true, [true, true]),
        (json!("none"), false, [false, false]),
        (named, true, [true, false]),
    ] {
        let mut body = request();
        body["tool_choice"] = choice.clone();
        let request = Input::parse(&body).unwrap();
        let encoded = wire(&request);
        assert_eq!(encoded["tools"], body["tools"]);
        assert_eq!(encoded["tool_choice"], choice);
        assert_eq!(encoded["parallel_tool_calls"], false);
        let policy = request.into_tools().unwrap();
        drop(body);
        assert_eq!(policy.required(), required);
        assert_eq!([policy.allows("read"), policy.allows("write")], allowed);
        assert!(!policy.allows("unlisted"));
        let mut summary = json!({});
        policy.populate(&mut summary);
        assert_eq!(summary["tool_choice"], choice);
        assert_eq!(
            summary["tools"],
            json!([
                {"type":"function","name":"read"}, {"type":"function","name":"write"}
            ])
        );
    }
    let ordinary = json!({"model":"writer","input":[{"role":"user","content":"ok"}]});
    let parsed = Input::parse(&ordinary).unwrap();
    assert!(parsed.history.is_none());
    let plain = wire(&parsed);
    assert!(parsed.into_tools().is_none());
    for key in ["tools", "tool_choice", "parallel_tool_calls"] {
        assert!(!plain.as_object().unwrap().contains_key(key));
    }
}

#[test]
fn tool_parameters_and_declarations_are_strictly_bounded() {
    let mut body = request();
    for choice in [
        json!(null),
        json!("READ"),
        json!({"type":"function","name":"READ"}),
        json!({"name":"read"}),
        json!({"type":"function","name":"read","extra":true}),
        json!({"type":"function","function":{"name":"read"}}),
    ] {
        body["tool_choice"] = choice;
        assert!(Input::parse(&body).is_err());
    }
    body = request();
    for invalid in [
        json!([]),
        json!([declaration("read"), declaration("read")]),
        json!(null),
        json!([declaration("")]),
        json!([declaration(&"x".repeat(65))]),
        json!([declaration("中文")]),
        json!([{"type":"function","name":"f"}]),
        json!([{"type":"function","name":"f","parameters":[]}]),
        json!([{"type":"function","name":"f","parameters":{},"strict":1}]),
        json!([{"type":"function","name":"f","parameters":{},"description":null}]),
        json!([{"type":"function","name":"f","parameters":{},"unknown":false}]),
        json!([{"type":"mcp","name":"f","parameters":{}}]),
    ] {
        body["tools"] = invalid;
        assert!(Input::parse(&body).is_err());
    }
    body["tools"] = (0..16).map(|n| declaration(&format!("f-{n}_"))).collect();
    assert!(Input::parse(&body).is_ok());
    body["tools"]
        .as_array_mut()
        .unwrap()
        .push(declaration("last"));
    assert!(Input::parse(&body).is_err());
}

#[test]
fn compact_definition_budget_counts_escaped_utf8_independently() {
    let mut body = request();
    for (i, name) in ["a".repeat(64), "b".repeat(64)].iter().enumerate() {
        let mut entry = declaration(name);
        entry["description"] = json!("");
        let padding = DEFINITION_LIMIT - serde_json::to_vec(&entry).unwrap().len();
        let escaped = "松\n"; // Three UTF-8 bytes and two bytes for the escaped newline.
        entry["description"] = (escaped.repeat(padding / 5) + &"a".repeat(padding % 5)).into();
        assert_eq!(serde_json::to_vec(&entry).unwrap().len(), DEFINITION_LIMIT);
        body["tools"][i] = entry;
    }
    assert!(Input::parse(&body).is_ok());
    let desc = &mut body["tools"][1]["description"];
    *desc = format!("{}x", desc.as_str().unwrap()).into();
    assert!(Input::parse(&body).is_err());
}

fn pair(index: u32) -> [Value; 2] {
    let suffix = format!("0123456789abcdef0123456789abcdef_{index}");
    let call = format!("call_{suffix}");
    [
        json!({"type":"function_call", "name":"read", "id":format!("fc_{suffix}"),
            "status":"completed", "call_id":call, "arguments":"{\"note\":\"树\"}"}),
        json!({"type":"function_call_output", "call_id":call, "output":"ok"}),
    ]
}

#[test]
fn pairs_are_remapped_per_attempt_without_reordering_any_items() {
    let mut body = request();
    body["tool_choice"] = json!("none");
    let message = json!({"role":"user","content":"go"});
    let [first, result] = pair(0);
    let [mut second, end] = pair(u32::MAX);
    second.as_object_mut().unwrap().remove("id");
    second.as_object_mut().unwrap().remove("status");
    body["input"] = json!([message, first, result, message, second, end, message]);
    let parsed = Input::parse(&body).unwrap();
    let next = wire(&parsed);
    assert_eq!(wire(&parsed)["model"], "upstream");
    for i in [0, 3, 6] {
        assert_eq!(next["input"][i], message);
    }
    assert_ne!(next["input"][1]["call_id"], next["input"][4]["call_id"]);
    let retry = wire(&parsed);
    for i in [1, 4] {
        let call = &next["input"][i];
        let result = &next["input"][i + 1];
        assert_ne!(call["call_id"], retry["input"][i]["call_id"]);
        assert_ne!(call["call_id"], body["input"][i]["call_id"]);
        assert_eq!(call["call_id"], result["call_id"]);
        assert_eq!(call["arguments"], body["input"][i]["arguments"]);
        assert_eq!(result["output"], body["input"][i + 1]["output"]);
        assert_eq!(call["type"], "function_call");
        assert_eq!(result["type"], "function_call_output");
        assert!(call.get("id").is_none() && call.get("status").is_none());
    }
}

#[test]
fn repeated_forged_or_invalid_call_handles_and_unpaired_results_fail_locally() {
    let mut request = request();
    let [call, result] = pair(0);
    for items in [
        json!([call]),
        json!([result]),
        json!([result, call]),
        json!([call, result, call, result]),
    ] {
        request["input"] = items;
        assert!(Input::parse(&request).is_err());
    }
    let nonce = "0123456789abcdef0123456789abcdef";
    for suffix in ["-1", "00", "+1", "", "7_1", "4294967296", " 1", "1.0"] {
        let mut altered = call.clone();
        let mut reply = result.clone();
        let suffix = format!("{nonce}_{suffix}");
        altered["id"] = format!("fc_{suffix}").into();
        altered["call_id"] = format!("call_{suffix}").into();
        reply["call_id"] = altered["call_id"].clone();
        request["input"] = json!([altered, reply]);
        assert!(Input::parse(&request).is_err());
    }
    let items: Vec<_> = (0..16).flat_map(pair).collect();
    request["input"] = Value::Array(items);
    assert!(Input::parse(&request).is_ok());
    request["input"].as_array_mut().unwrap().extend(pair(16));
    assert!(Input::parse(&request).is_err());
}

#[test]
fn nested_argument_budget_applies_to_the_inner_json() {
    let args = |length: usize| format!("{{\"list\":[{}0]}}", "0,".repeat(length - 1));
    assert!(valid_arguments(&args(16_383)));
    assert!(!valid_arguments(&args(16_384)));
    let deep = format!("{{\"list\":{}{} }}", "[".repeat(128), "]".repeat(128));
    for invalid in ["", "true", "[]", "{}{}", "{", &deep] {
        assert!(!valid_arguments(invalid));
    }
    let exact = format!("{{}}{}", " ".repeat(ARGUMENT_LIMIT - 2));
    assert!(valid_arguments(&exact));
    assert!(!valid_arguments(&(exact + " ")));
}
