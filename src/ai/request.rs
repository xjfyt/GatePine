//! The provider receives a newly constructed request. No downstream identity,
//! custom header, query, or URI may influence its credential or destination.
use crate::model::{AiTarget, Service};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde_json::Value;
use std::{error::Error, time::Duration};

const INPUT_LIMIT: usize = 2 * 1024 * 1024;

pub(super) async fn read(req: Request) -> Result<Value, StatusCode> {
    let headers = req.headers();
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    if !types
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        || types.next().is_some()
        || headers
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let bytes = tokio::time::timeout(
        Duration::from_secs(15),
        to_bytes(req.into_body(), INPUT_LIMIT),
    )
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
    .map_err(|e| {
        let mut cause = e.source();
        while let Some(err) = cause {
            if err.is::<http_body_util::LengthLimitError>() {
                return StatusCode::PAYLOAD_TOO_LARGE;
            }
            cause = err.source();
        }
        StatusCode::BAD_REQUEST
    })?;
    if !super::json_within_budget(&bytes, 65_536) {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)
}

fn origin(service: &Service) -> Option<String> {
    let [ep] = service.endpoints.as_slice() else {
        return None;
    };
    let host = if ep.host.contains(':') {
        format!("[{}]", ep.host)
    } else {
        ep.host.clone()
    };
    Some(format!("{}://{host}:{}", service.protocol, ep.port))
}

pub(super) fn headers(
    target: &AiTarget,
    service: &Service,
    stream: bool,
    lookup: impl Fn(&str) -> Option<String>,
) -> Option<HeaderMap> {
    let mut headers = HeaderMap::new();
    let json = HeaderValue::from_static("application/json");
    headers.insert(header::CONTENT_TYPE, json.clone());
    headers.insert(
        header::ACCEPT,
        if stream {
            HeaderValue::from_static("text/event-stream")
        } else {
            json
        },
    );
    if target.provider == "anthropic" {
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    }
    let name = &target.key_env;
    if name.is_empty() {
        return Some(headers);
    }
    if lookup(&format!("{name}_ORIGIN"))? != origin(service)? {
        return None;
    }
    let secret = lookup(name)?;
    if secret.is_empty() || secret.len() > 8192 || !secret.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let (field, mut value) = match target.provider.as_str() {
        "openai" => (
            "authorization",
            HeaderValue::from_str(&format!("Bearer {secret}")).ok()?,
        ),
        "anthropic" => ("x-api-key", HeaderValue::from_str(&secret).ok()?),
        "gemini" => ("x-goog-api-key", HeaderValue::from_str(&secret).ok()?),
        _ => return None,
    };
    value.set_sensitive(true);
    headers.insert(field, value);
    Some(headers)
}

pub(super) fn build(path: String, bytes: Vec<u8>, headers: HeaderMap) -> Option<Request> {
    let mut request = Request::post(path).body(Body::from(bytes)).ok()?;
    *request.headers_mut() = headers;
    request.extensions_mut().insert(crate::proxy::OriginOnly);
    Some(request)
}
