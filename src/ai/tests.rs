use super::*;
use crate::model::{Config, HostHeader};
use axum::body::{Body, to_bytes};
use std::sync::Arc;

fn config() -> Config {
    serde_json::from_value(json!({
        "services":[{"id":"origin","protocol":"http","endpoints":[{"host":"::1","port":8000}]}],
        "policies":[{"id":"auth","apiKeyEnv":"GATEPINE_KEY_DEMO"}],
        "routes":[{"id":"private","action":"ai","policyIds":["auth"]}],
        "aiTargets":[{"id":"a","routeId":"private","alias":"demo","provider":"openai",
             "serviceId":"origin","model":"org/model:2"}]
    }))
    .unwrap()
}

#[test]
fn validates_only_explicit_authenticated_collections() {
    let cfg = config();
    validate(&Config::default()).unwrap();
    validate(&cfg).unwrap();
    let invalid: &[fn(&mut Config)] = &[
        |c| c.routes.clear(),
        |c| {
            c.routes[0].query.insert("x".into(), "y".into());
        },
        |c| c.routes[0].action = "proxy".into(),
        |c| c.routes[0].policy_ids.clear(),
        |c| c.policies[0].api_key_env.clear(),
        |c| c.ai_targets.clear(),
        |c| c.ai_targets.push(c.ai_targets[0].clone()),
        |c| c.ai_targets[0].route_id = "other".into(),
        |c| c.ai_targets[0].service_id = "other".into(),
        |c| c.ai_targets[0].model = "a/../b".into(),
        |c| c.ai_targets[0].alias = "a//b".into(),
        |c| c.ai_targets[0].base_path = "/v1/".into(),
        |c| c.ai_targets[0].base_path = "/v1?x=2".into(),
        |c| c.ai_targets[0].provider = "gemini".into(),
        |c| c.ai_targets[0].key_env = "GATEPINE_KEY_DEMO".into(),
        |c| c.ai_targets[0].priority = 1001,
        |c| c.ai_targets[0].weight = 1001,
        |c| c.ai_targets[0].rpm = 1_000_001,
        |c| c.ai_targets[0].max_concurrency = 1025,
        |c| c.services[0].preserve_host = true,
        |c| c.services[0].host_header = Some(Box::new(HostHeader::RequestName {})),
        |c| c.services[0].host_header = Some(Box::new(HostHeader::RequestAuthority {})),
        |c| {
            c.services[0].host_header = Some(Box::new(HostHeader::Fixed {
                value: "origin.test".into(),
            }))
        },
        |c| c.services[0].protocol = "tcp".into(),
        |c| c.services[0].server_name = "provider.example".into(),
        |c| c.services[0].endpoints[0].host = "localhost".into(),
    ];
    for change in invalid {
        let mut bad = cfg.clone();
        change(&mut bad);
        assert!(validate(&bad).is_err(), "{bad:?}");
    }
}

#[test]
fn remote_credentials_require_one_https_origin() {
    let mut cfg = config();
    cfg.services[0].endpoints[0].host = "upstream.example".into();
    cfg.ai_targets[0].key_env = "GATEPINE_AI_DEMO".into();
    assert!(validate(&cfg).is_err());
    cfg.services[0].protocol = "https".into();
    validate(&cfg).unwrap();
    let mut ep = cfg.services[0].endpoints[0].clone();
    ep.port += 1;
    cfg.services[0].endpoints.push(ep);
    assert!(validate(&cfg).is_err());
    cfg.services[0].endpoints.pop();
    cfg.ai_targets[0].key_env.clear();
    assert!(validate(&cfg).is_err());
}

#[test]
fn credential_lookup_is_origin_bound_and_provider_specific() {
    let mut cfg = config();
    let target = &mut cfg.ai_targets[0];
    let svc = &cfg.services[0];
    target.key_env = "GATEPINE_AI_DEMO".into();
    let lookup = |k: &str| match k {
        "GATEPINE_AI_DEMO_ORIGIN" => Some("http://[::1]:8000".to_owned()),
        "GATEPINE_AI_DEMO" => Some("fixture".to_owned()),
        _ => None,
    };
    for (provider, field) in [
        ("openai", "authorization"),
        ("anthropic", "x-api-key"),
        ("gemini", "x-goog-api-key"),
    ] {
        target.provider = provider.into();
        let h = request::headers(target, svc, true, lookup).unwrap();
        assert!(h[field].is_sensitive());
        assert_eq!(h["accept"], "text/event-stream");
        assert!(!format!("{h:?}").contains("fixture"));
        assert_eq!(h.contains_key("anthropic-version"), provider == "anthropic");
    }
    assert!(request::headers(target, svc, false, |_| None).is_none());
    let mut moved = svc.clone();
    moved.endpoints[0].port += 1;
    assert!(request::headers(target, &moved, false, lookup).is_none());
}

#[test]
fn priority_then_weight_draws_never_repeat() {
    let a = AiTarget {
        weight: 3,
        ..Default::default()
    };
    let b = AiTarget::default();
    let standby = AiTarget {
        priority: 1,
        weight: 1000,
        ..Default::default()
    };
    let mut choices = vec![&a, &standby, &b];
    assert_eq!(
        take(&mut choices, |n| {
            assert_eq!(n, 4);
            3
        }),
        Some(&b)
    );
    assert_eq!(take(&mut choices, |n| n - 1), Some(&a));
    assert_eq!(take(&mut choices, |_| 0), Some(&standby));
    assert_eq!(take(&mut choices, |_| panic!()), None);
}

#[tokio::test]
async fn catalog_and_selection_obey_route_and_service_acl() {
    let mut cfg = config();
    let mut denied = cfg.services[0].clone();
    denied.id = "blocked".into();
    denied.deny_ips = vec!["127.0.0.0/8".into()];
    cfg.services.push(denied);
    for (id, route, alias, service) in [
        ("b", "private", "demo", "blocked"),
        ("c", "private", "private-only", "blocked"),
        ("d", "other", "unrelated", "origin"),
    ] {
        cfg.ai_targets.push(AiTarget {
            id: id.into(),
            route_id: route.into(),
            alias: alias.into(),
            service_id: service.into(),
            ..cfg.ai_targets[0].clone()
        });
    }
    let snap = Snapshot {
        revision: 1,
        ready: true,
        index: crate::index::Index::new(&cfg),
        tls: crate::tls::build(&cfg, std::path::Path::new(".")).unwrap(),
        config: Arc::new(cfg),
    };
    let route = &snap.config.routes[0];
    let peer = "127.0.0.1:10000".parse().unwrap();
    let body = models(&snap, route, peer, &[]).0.into_body();
    let catalog: Value = serde_json::from_slice(&to_bytes(body, 1024).await.unwrap()).unwrap();
    assert_eq!(catalog["data"].as_array().unwrap().len(), 1);
    assert_eq!(catalog["data"][0]["id"], "demo");
    let restricted = ["private-only".to_string(), "unrelated".to_string()];
    let body = models(&snap, route, peer, &restricted).0.into_body();
    let catalog: Value = serde_json::from_slice(&to_bytes(body, 1024).await.unwrap()).unwrap();
    assert_eq!(catalog["data"], json!([]));
    assert!(!permitted(&restricted, "demo"));
    assert!(permitted(&restricted, "private-only"));
    assert_eq!(
        match_model(&snap, route, peer, "demo", Task::Chat).unwrap(),
        [&snap.config.ai_targets[0]]
    );
    assert_eq!(
        match_model(&snap, route, peer, "private-only", Task::Chat).unwrap_err(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        match_model(&snap, route, peer, "unrelated", Task::Chat).unwrap_err(),
        StatusCode::NOT_FOUND
    );
}

#[test]
fn count_only_structural_separators_and_validate_request_shape() {
    let sample = serde_json::to_vec(&json!({"text":"a, \"[b]{c}\\","ids":[1,2]})).unwrap();
    assert!(json_within_budget(&sample, 4));
    assert!(!json_within_budget(&sample, 3));
    assert!(request_shape(&json!({"model":"m","messages":[]}), Task::Chat).is_none());
    assert!(
        request_shape(
            &json!({"model":"m","messages":[{}],"stream":"true"}),
            Task::Chat
        )
        .is_none()
    );
    assert!(
        request_shape(
            &json!({"model":"m","input":"a","stream":true}),
            Task::Embeddings
        )
        .is_none()
    );
    assert_eq!(
        request_shape(&json!({"model":"m","messages":[{}]}), Task::Chat),
        Some(("m", false))
    );
}

#[tokio::test]
async fn ingress_rejects_unsupported_or_oversized_payloads() {
    let read = |mime: &str, b: Body| {
        request::read(
            Request::post("/")
                .header("content-type", mime)
                .body(b)
                .unwrap(),
        )
    };
    assert_eq!(
        read("text/plain", Body::from("{}")).await,
        Err(StatusCode::UNSUPPORTED_MEDIA_TYPE)
    );
    assert_eq!(
        read("application/json", Body::from("{")).await,
        Err(StatusCode::BAD_REQUEST)
    );
    assert_eq!(
        read(
            "application/json",
            Body::from(vec![b' '; 2 * 1024 * 1024 + 1])
        )
        .await,
        Err(StatusCode::PAYLOAD_TOO_LARGE)
    );
    assert_eq!(
        read("application/json; charset=utf-8", Body::from("{}")).await,
        Ok(json!({}))
    );
}

#[test]
fn instance_limit_is_a_bounded_positive_integer() {
    for n in [1, 32, 1024] {
        assert_eq!(parse_capacity(&n.to_string()).unwrap(), n);
    }
    for invalid in ["", "0", "-1", "1025", "32.0", "10 ", "one"] {
        assert!(parse_capacity(invalid).is_err());
    }
}

#[test]
fn task_opt_in_preserves_existing_protocols_and_isolates_responses() {
    let mut cfg = config();
    for (provider, task, expected) in [
        ("openai", "", [true, true, false]),
        ("openai", "chat", [true, false, false]),
        ("openai", "embeddings", [false, true, false]),
        ("openai", "responses", [false, false, true]),
        ("anthropic", "", [true, false, false]),
        ("gemini", "chat", [true, false, false]),
    ] {
        let t = &mut cfg.ai_targets[0];
        t.provider = provider.into();
        t.task = task.into();
        t.model = "demo".into();
        t.tpm = 1_000_000_000;
        assert_eq!(
            [Task::Chat, Task::Embeddings, Task::Responses].map(|k| k.accepts(t)),
            expected
        );
        validate(&cfg).unwrap();
    }
    let t = &mut cfg.ai_targets[0];
    t.tpm += 1;
    assert!(validate(&cfg).is_err());
    cfg.ai_targets[0].tpm = 0;
    for (provider, task) in [
        ("openai", "any"),
        ("gemini", "responses"),
        ("anthropic", "embeddings"),
        ("anthropic", "responses"),
    ] {
        cfg.ai_targets[0].provider = provider.into();
        cfg.ai_targets[0].task = task.into();
        assert!(validate(&cfg).is_err());
    }
}

#[test]
fn task_selection_does_not_fall_back_to_unauthorized_targets() {
    let mut cfg = config();
    cfg.services.push(crate::model::Service {
        id: "restricted".into(),
        deny_ips: vec!["127.0.0.0/8".into()],
        ..cfg.services[0].clone()
    });
    for (name, service) in [("chat", "origin"), ("responses", "restricted")] {
        cfg.ai_targets.push(AiTarget {
            id: name.into(),
            service_id: service.into(),
            task: name.into(),
            ..cfg.ai_targets[0].clone()
        });
    }
    let snap = Snapshot {
        revision: 1,
        ready: true,
        index: crate::index::Index::new(&cfg),
        tls: crate::tls::build(&cfg, std::path::Path::new(".")).unwrap(),
        config: Arc::new(cfg),
    };
    let route = &snap.config.routes[0];
    let local = "127.0.0.1:33777".parse().unwrap();
    let other = "10.0.0.1:33777".parse().unwrap();
    assert_eq!(
        match_model(&snap, route, local, "demo", Task::Responses).unwrap_err(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        match_model(&snap, route, other, "demo", Task::Responses).unwrap(),
        [&snap.config.ai_targets[2]]
    );
    assert_eq!(
        match_model(&snap, route, local, "demo", Task::Embeddings).unwrap(),
        [&snap.config.ai_targets[0]]
    );
}

#[test]
fn responses_shape_requires_nonempty_input_and_boolean_stream() {
    for input in [json!(""), json!([]), json!(null), json!(false)] {
        assert!(request_shape(&json!({"model":"m","input":input}), Task::Responses).is_none());
    }
    for input in [json!("hello"), json!([{"role":"user","content":"hello"}])] {
        let v = json!({"model":"m","input":input,"stream":true});
        assert_eq!(request_shape(&v, Task::Responses), Some(("m", true)));
        assert!(request_shape(&v, Task::Embeddings).is_none());
        assert!(request_shape(&v, Task::Chat).is_none());
    }
    assert!(
        request_shape(
            &json!({"model":"m","input":"ok","stream":1}),
            Task::Responses
        )
        .is_none()
    );
}

#[test]
fn deployment_capabilities_preserve_legacy_and_enforce_adapter_boundaries() {
    let mut cfg = config();
    let input = json!({"messages":[{"role":"tool","content":"value"}]});
    let needs = capabilities::Required::from_input(Task::Chat, false, &input);
    let legacy = &cfg.ai_targets[0];
    assert!(needs.compatible(legacy));
    assert!(
        serde_json::to_value(legacy)
            .unwrap()
            .get("capabilities")
            .is_none()
    );
    cfg.ai_targets[0].capabilities = Some(Vec::new());
    validate(&cfg).unwrap();
    assert!(!needs.compatible(&cfg.ai_targets[0]));
    assert_eq!(
        serde_json::to_value(&cfg.ai_targets[0]).unwrap()["capabilities"],
        json!([])
    );
    for (protocol, task, declarations, valid) in [
        (
            "openai",
            "chat",
            vec!["tools", "vision", "stream", "streamUsage"],
            true,
        ),
        ("anthropic", "chat", vec!["jsonObject"], false),
        ("anthropic", "chat", vec!["jsonSchema"], true),
        (
            "gemini",
            "",
            vec!["tools", "jsonObject", "jsonSchema"],
            true,
        ),
        ("openai", "embeddings", vec![], true),
        ("openai", "embeddings", vec!["stream"], false),
        ("openai", "responses", vec!["tools"], true),
        ("openai", "responses", vec!["tools", "tools"], false),
        ("openai", "responses", vec!["stream", "streamUsage"], false),
        ("openai", "responses", vec!["stream"], true),
        ("openai", "responses", vec!["jsonObject"], true),
        ("openai", "responses", vec!["jsonSchema"], true),
        (
            "openai",
            "responses",
            vec!["stream", "jsonSchema", "jsonObject", "tools"],
            true,
        ),
        ("openai", "responses", vec!["vision"], false),
        (
            "openai",
            "responses",
            vec!["jsonObject", "jsonObject"],
            false,
        ),
        ("openai", "", vec!["streamUsage"], false),
        ("openai", "", vec!["tools", "tools"], false),
        ("openai", "", vec!["unknown"], false),
    ] {
        let t = &mut cfg.ai_targets[0];
        t.task = task.into();
        t.model = "model".into();
        t.provider = protocol.into();
        t.capabilities = Some(declarations.iter().map(|s| s.to_string()).collect());
        assert_eq!(
            validate(&cfg).is_ok(),
            valid,
            "{protocol} {task} {declarations:?}"
        );
    }
}

#[test]
fn responses_require_explicit_format_support_on_the_same_deployment_as_stream() {
    for (kind, feature, other) in [
        ("json_object", "jsonObject", "jsonSchema"),
        ("json_schema", "jsonSchema", "jsonObject"),
    ] {
        let request = json!({"input":"question","text":{"format":{"type":kind}}});
        for stream in [false, true] {
            let needs = capabilities::Required::from_input(Task::Responses, stream, &request);
            let text = capabilities::Required::from_input(
                Task::Responses,
                stream,
                &json!({
                    "input":"question", "text":{"format":{"type":"text"}}
                }),
            );
            let mut target = AiTarget {
                task: "responses".into(),
                provider: "openai".into(),
                ..Default::default()
            };
            assert!(!needs.compatible(&target));
            assert!(text.compatible(&target));
            target.capabilities = Some(vec![]);
            assert_eq!(text.compatible(&target), !stream);
            assert!(!needs.compatible(&target));
            target.capabilities = Some(vec!["stream".into(), other.into()]);
            assert!(!needs.compatible(&target));
            target.capabilities = Some(vec![feature.into()]);
            assert_eq!(needs.compatible(&target), !stream);
            target.capabilities = Some(vec![feature.into(), "stream".into()]);
            assert!(needs.compatible(&target));
            let chat = capabilities::Required::from_input(Task::Chat, false, &request);
            target.task = "chat".into();
            target.capabilities = Some(vec![]);
            assert!(chat.compatible(&target));
        }
    }
}

#[test]
fn response_tools_require_explicit_support_even_when_replaying_with_choice_none() {
    let mut target = AiTarget {
        task: "responses".into(),
        provider: "openai".into(),
        ..Default::default()
    };
    for choice in [
        json!("auto"),
        json!("none"),
        json!({"type":"function","name":"f"}),
    ] {
        let request = json!({
            "input":"question",
            "tools":[{"type":"function","name":"f","parameters":{}}],
            "tool_choice":choice,
            "text":{"format":{"type":"json_object"}}
        });
        let required = capabilities::Required::from_input(Task::Responses, true, &request);
        let tools = capabilities::Required::from_input(
            Task::Responses,
            false,
            &json!({
                "tools":request["tools"], "tool_choice":choice
            }),
        );
        target.capabilities = None;
        assert!(!required.compatible(&target));
        assert!(!tools.compatible(&target));
        for mask in 0..8 {
            target.capabilities = Some(
                ["tools", "stream", "jsonObject"]
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask & (1 << i) != 0)
                    .map(|(_, name)| (*name).to_string())
                    .collect(),
            );
            assert_eq!(required.compatible(&target), mask == 7);
            assert_eq!(tools.compatible(&target), mask & 1 != 0);
        }
    }
}

#[test]
fn candidate_requires_each_requested_capability_including_tool_history() {
    let mut t = AiTarget::default();
    for (feature, value) in [
        (
            "tools",
            json!({"messages":[{
                "role":"assistant", "tool_calls":[{"type":"function"}]
            }]}),
        ),
        (
            "tools",
            json!({"messages":[{"role":"function","content":"result"}]}),
        ),
        ("tools", json!({"tools":[{"type":"function"}]})),
        ("tools", json!({"functions":[{"name":"f"}]})),
        ("tools", json!({"tool_choice":"required"})),
        (
            "vision",
            json!({"messages":[{"content":[{"type":"text"},{"type":"image_url"}]}]}),
        ),
        (
            "jsonObject",
            json!({"response_format":{"type":"json_object"}}),
        ),
        (
            "jsonSchema",
            json!({"response_format":{"type":"json_schema"}}),
        ),
    ] {
        let needed = capabilities::Required::from_input(Task::Chat, false, &value);
        t.capabilities = Some(vec![]);
        assert!(!needed.compatible(&t), "{value}");
        t.capabilities = Some(vec![feature.into()]);
        assert!(needed.compatible(&t), "{value}");
    }
    let input = json!({"stream_options":{"include_usage":true}, "tools":[{}]});
    let needed = capabilities::Required::from_input(Task::Chat, true, &input);
    t.capabilities = Some(vec!["stream".into(), "tools".into()]);
    assert!(!needed.compatible(&t));
    t.capabilities.as_mut().unwrap().push("streamUsage".into());
    assert!(needed.compatible(&t));
    t.capabilities = Some(vec![]);
    assert!(!capabilities::Required::from_input(Task::Responses, true, &input).compatible(&t));
    assert!(capabilities::Required::from_input(Task::Embeddings, false, &input).compatible(&t));
}
