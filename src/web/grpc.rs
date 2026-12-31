//! Encode local upstream failures as a gRPC trailers-only response. A rejected
//! stream may still be writing its first message when admission fails.
use axum::{body::Body, extract::Request, response::Response};
use http::{
    Method, StatusCode, Version,
    header::{self, HeaderValue},
};

pub(super) fn native(req: &Request) -> bool {
    if req.version() != Version::HTTP_2 || req.method() != Method::POST {
        return false;
    }
    let Some(value) = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
    else {
        return false;
    };
    let mime = value.split(';').next().unwrap_or_default().trim();
    let kind = mime.split_once('+').map_or(mime, |(kind, _)| kind);
    kind.eq_ignore_ascii_case("application/grpc")
}

/// Some streaming clients submit HEADERS and the first DATA frame as
/// separate operations. Ending the stream while that first write is in
/// progress can mask the RPC status as a client-side send failure. Discard
/// at most one frame, never wait for a complete message or a half-close.
/// A client waiting for the server to speak first is bounded by the timer.
pub(crate) async fn on_rejection(req: &mut Request) {
    use axum::body::HttpBody;
    use http_body_util::BodyExt;
    if native(req) && !req.body().is_end_stream() {
        let _ = tokio::time::timeout(std::time::Duration::from_millis(10), req.body_mut().frame())
            .await;
    }
}

pub(super) fn failure(res: &mut Response, reason: &str) {
    let status = match reason {
        "service_busy" | "no_healthy" | "shutdown" | "upstream_error" => "14",
        "upstream_timeout" => "4",
        _ => return,
    };
    *res.status_mut() = StatusCode::OK;
    *res.body_mut() = Body::empty();
    let headers = res.headers_mut();
    headers.remove(header::CONTENT_LENGTH);
    headers.remove(header::CONTENT_ENCODING);
    headers.remove("grpc-status-details-bin");
    headers.remove("grpc-message");
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/grpc"),
    );
    headers.insert("grpc-status", HeaderValue::from_static(status));
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::HttpBody, response::IntoResponse};

    #[test]
    fn only_native_rpc_calls_use_trailers_only_errors() {
        for (value, version, expected) in [
            ("application/grpc", Version::HTTP_2, true),
            (
                "application/grpc+proto; charset=utf8",
                Version::HTTP_2,
                true,
            ),
            ("application/grpc-web+proto", Version::HTTP_2, false),
            ("application/grpc", Version::HTTP_11, false),
            ("application/json", Version::HTTP_2, false),
        ] {
            let req = Request::post("/rpc")
                .version(version)
                .header(header::CONTENT_TYPE, value)
                .body(Body::empty())
                .unwrap();
            assert_eq!(native(&req), expected);
        }
    }

    #[test]
    fn local_rejections_finish_with_headers_and_do_not_change_origin_responses() {
        for (reason, code) in [
            ("service_busy", "14"),
            ("no_healthy", "14"),
            ("upstream_timeout", "4"),
        ] {
            let mut r = (StatusCode::SERVICE_UNAVAILABLE, "unavailable").into_response();
            r.headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from_static("11"));
            failure(&mut r, reason);
            assert_eq!(r.status(), StatusCode::OK);
            assert_eq!(r.headers()["grpc-status"], code);
            assert_eq!(r.headers()[header::CONTENT_TYPE], "application/grpc");
            assert!(!r.headers().contains_key(header::CONTENT_LENGTH));
            assert!(r.body().is_end_stream());
        }
        let mut origin = StatusCode::SERVICE_UNAVAILABLE.into_response();
        failure(&mut origin, "upstream");
        assert_eq!(origin.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!origin.headers().contains_key("grpc-status"));
    }
}
