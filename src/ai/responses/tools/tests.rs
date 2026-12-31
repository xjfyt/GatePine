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
