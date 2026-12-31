use super::*;
use crate::model::{AggregateSource, Config, Route};
use axum::http::Request as HttpRequest;
use http_body_util::BodyExt;
use serde_json::{Value, json};

fn plan() -> Aggregate {
    Aggregate {
        sources: ["first", "second", "third"]
            .into_iter()
            .map(|name| AggregateSource {
                name: name.to_owned(),
                required: name != "third",
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn sample() -> Part {
    Ok(br#"{"exact":9007199254740993,"literal":0.0000100}"#.to_vec())
}

#[test]
fn optional_error_keeps_original_numbers_and_order() {
    let (status, complete, bytes) = render(
        &plan(),
        &[sample(), Ok(b"[true]".to_vec()), Err(Issue::InvalidJson)],
    )
    .unwrap();
    assert_eq!(status, StatusCode::OK);
    assert!(!complete);
    assert_eq!(bytes, br#"{"complete":false,"data":{"first":{"exact":9007199254740993,"literal":0.0000100},"second":[true]},"errors":{"third":"invalid_json"}}"#);
}

#[test]
fn required_error_suppresses_all_data_and_controls_status() {
    for (one, two, status) in [
        (Issue::InvalidJson, Issue::TooLarge, 502),
        (Issue::Busy, Issue::Upstream, 503),
        (Issue::Unavailable, Issue::Timeout, 504),
    ] {
        let (code, complete, raw) = render(&plan(), &[Err(one), Err(two), sample()]).unwrap();
        assert_eq!(code.as_u16(), status);
        assert!(!complete);
        let value: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(
            value,
            json!({"complete":false,"data":{},"errors":{"first":one.label(),"second":two.label()}})
        );
    }
    let (status, _, raw) = render(
        &plan(),
        &[sample(), Err(Issue::Upstream), Err(Issue::Timeout)],
    )
    .unwrap();
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(!raw.windows(5).any(|window| window == b"exact"));
}

#[test]
fn final_bound_and_source_count_are_checked() {
    assert!(render(&plan(), &[sample(), sample()]).is_none());
    assert!(render(&plan(), &[sample(), Ok(vec![b' '; MAX_OUTPUT]), sample()]).is_none());
    let mut max = plan();
    max.sources.push(AggregateSource {
        name: "fourth".to_string(),
        ..Default::default()
    });
    let mut raw = vec![b' '; payload::MAX_BYTES];
    raw[0] = b'[';
    *raw.last_mut().unwrap() = b']';
    let (_, complete, bytes) = render(
        &max,
        &[Ok(raw.clone()), Ok(raw.clone()), Ok(raw.clone()), Ok(raw)],
    )
    .unwrap();
    assert!(complete);
    assert!(bytes.len() <= MAX_OUTPUT);
    let grouped: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(grouped["data"].as_object().unwrap().len(), 4);
}

#[test]
fn only_bodyless_unconditional_reads_are_accepted() {
    let empty = || Body::empty();
    assert!(!invalid_request(
        &HttpRequest::get("/")
            .header("content-length", "0")
            .body(empty())
            .unwrap(),
        false
    ));
    for name in [
        "if-modified-since",
        "if-match",
        "if-unmodified-since",
        "range",
        "upgrade",
        "trailer",
        "transfer-encoding",
        "content-length",
    ] {
        let req = HttpRequest::get("/")
            .header(name, "1")
            .body(empty())
            .unwrap();
        assert!(invalid_request(&req, false), "{name}");
    }
    assert!(invalid_request(
        &HttpRequest::get("/?").body(empty()).unwrap(),
        false
    ));
    assert!(invalid_request(
        &HttpRequest::get("/").body(Body::from("x")).unwrap(),
        false
    ));
    assert!(invalid_request(
        &HttpRequest::get("/").body(empty()).unwrap(),
        true
    ));
    assert!(!invalid_request(
        &HttpRequest::builder()
            .method(Method::OPTIONS)
            .header("range", "bytes=1-2")
            .body(empty())
            .unwrap(),
        false
    ));
}

#[tokio::test]
async fn capacity_follows_the_last_byte_owner_including_slices() {
    let registry = Registry::default();
    let config = Config::default();
    assert!(registry.snapshot(&config).is_none());
    let configured = Config {
        routes: vec![Route {
            aggregate: Some(Box::new(plan())),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert_eq!(registry.snapshot(&configured).unwrap()["inUse"], 0);
    let mut bodies = Vec::new();
    for _ in 0..16 {
        let (attempt, slot) = registry.start().unwrap();
        attempt.source(None);
        attempt.finish(Outcome::Complete);
        let bytes = Bytes::from_owner(Leased {
            bytes: vec![b'x'; 4096],
            _slot: slot,
        });
        let reply = json(StatusCode::OK, bytes);
        let wire = reply
            .into_body()
            .frame()
            .await
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap();
        bodies.push(wire.slice(10..20));
    }
    assert!(registry.start().is_none());
    let snapshot = registry.snapshot(&config).unwrap();
    assert_eq!(snapshot["inUse"], 16);
    assert_eq!(snapshot["failed"], 1);
    assert_eq!(snapshot["rejected"], 1);
    assert_eq!(snapshot["sources"]["ok"], 16);
    bodies.pop();
    let (attempt, slot) = registry.start().unwrap();
    attempt.source(Some(Issue::Unavailable));
    drop((attempt, slot, bodies));
    let snapshot = registry.snapshot(&config).unwrap();
    assert_eq!(snapshot["inUse"], 0);
    assert_eq!(snapshot["cancelled"], 1);
    assert_eq!(snapshot["sources"]["unavailable"], 1);
    assert_eq!(snapshot["complete"], 16);
}

#[tokio::test]
async fn global_failures_contain_only_the_reserved_name() {
    for issue in [
        Issue::Timeout,
        Issue::Busy,
        Issue::Upstream,
        Issue::Unavailable,
    ] {
        let reply = failure(issue);
        assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(reply.headers()[header::CONTENT_TYPE], "application/json");
        let bytes = reply.into_body().collect().await.unwrap().to_bytes();
        let obj: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            obj,
            json!({"complete":false,"data":{},"errors":{"_gateway":issue.label()}})
        );
    }
}
