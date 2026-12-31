//! Observe RPC completion without modifying metadata. Encode local upstream
//! failures as a gRPC trailers-only response.
use crate::metrics::GrpcStatus;
use axum::{body::Body, extract::Request, response::Response};
use http::{
    HeaderMap, Method, StatusCode, Version,
    header::{self, HeaderValue},
};

/// A status in the first header block is legal only for Trailers-Only.
/// Preserve wire data but fold duplicates and invalid values into one code.
pub(super) fn status(headers: &HeaderMap, terminal: bool) -> GrpcStatus {
    let mut values = headers.get_all("grpc-status").iter();
    match values.next() {
        None => GrpcStatus::MISSING,
        Some(value) if terminal && values.next().is_none() => GrpcStatus::parse(value.as_bytes()),
        Some(_) => GrpcStatus::INVALID,
    }
}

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
    use crate::{
        metrics::Metrics,
        web::{Access, measure_request, measure_response},
    };
    use axum::{
        body::{Bytes, HttpBody},
        response::IntoResponse,
    };
    use http_body::Frame;
    use http_body_util::{BodyExt, StreamBody};
    use std::{convert::Infallible, sync::Arc};

    fn start(metrics: &Arc<Metrics>) -> Access {
        let req = Request::post("/probe")
            .version(Version::HTTP_2)
            .header(header::CONTENT_TYPE, "application/grpc")
            .body(Body::empty())
            .unwrap();
        let (_, mut log) = measure_request(metrics, req);
        log.route = "probe".into();
        log.service = "origin".into();
        log.trace.reason = "upstream";
        log
    }

    #[test]
    fn bounded_codes_and_trailers_only_status_keep_transport_diagnosis() {
        let metrics = Arc::new(Metrics::new());
        for n in 0..=16 {
            let mut response = Response::new(Body::empty());
            response.headers_mut().insert("grpc-status", n.into());
            drop(measure_response(start(&metrics), response));
            let view = metrics.snapshot();
            assert_eq!(view["logs"][0]["grpcStatus"], n.to_string());
            assert_eq!(view["logs"][0]["status"], 200);
        }
        for raw in ["", "-1", "00", "03", "17", "900", "private"] {
            let mut response = Response::new(Body::empty());
            response
                .headers_mut()
                .insert("grpc-status", HeaderValue::from_static(raw));
            drop(measure_response(start(&metrics), response));
            assert_eq!(metrics.snapshot()["logs"][0]["grpcStatus"], "invalid");
        }
        let mut duplicate = HeaderMap::new();
        duplicate.append("grpc-status", HeaderValue::from_static("0"));
        assert_eq!(status(&duplicate, false), GrpcStatus::INVALID);
        duplicate.append("grpc-status", HeaderValue::from_static("0"));
        assert_eq!(status(&duplicate, true), GrpcStatus::INVALID);

        drop(measure_response(
            start(&metrics),
            Response::new(Body::empty()),
        ));
        assert_eq!(metrics.snapshot()["logs"][0]["grpcStatus"], "missing");
        let mut busy = start(&metrics);
        busy.trace.reason = "service_busy";
        let response = measure_response(busy, StatusCode::SERVICE_UNAVAILABLE.into_response());
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["grpc-status"], "14");
        drop(response);
        let view = metrics.snapshot();
        assert_eq!(view["logs"][0]["status"], 503);
        assert_eq!(view["logs"][0]["grpcStatus"], "14");
        assert_eq!(view["grpc"]["requests"], 26);
        assert_eq!(view["grpc"]["errors"], 25);
        assert_eq!(view["errors"], 25);
        assert_eq!(view["statusCodes"]["success"], 25);
        for group in ["routes", "services", "apis"] {
            assert_eq!(view[group][0]["errors"], 25);
        }
        assert!(!view.to_string().contains("private"));
        let export = metrics.prometheus();
        assert!(!export.contains("private"));
        assert!(export.contains("gatepine_grpc_requests_total{status=\"14\"} 2\n"));
    }

    #[tokio::test]
    async fn rpc_trailers_are_forwarded_and_cancellation_has_its_own_status() {
        let metrics = Arc::new(Metrics::new());
        let mut metadata = HeaderMap::new();
        metadata.insert("grpc-status", HeaderValue::from_static("7"));
        metadata.insert("grpc-message", HeaderValue::from_static("private"));
        let frames = futures_util::stream::iter([
            Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"abc"))),
            Ok(Frame::trailers(metadata.clone())),
        ]);
        let response = Response::new(Body::new(StreamBody::new(frames)));
        let mut body = measure_response(start(&metrics), response).into_body();
        body.frame().await.unwrap().unwrap();
        let active = metrics.snapshot();
        assert_eq!(active["bytesOut"], 3);
        assert_eq!(active["grpc"]["requests"], 0);
        let trailers = body
            .frame()
            .await
            .unwrap()
            .unwrap()
            .into_trailers()
            .unwrap();
        assert_eq!(trailers, metadata);
        drop(body);
        let done = metrics.snapshot();
        assert_eq!(done["bytesOut"], 3);
        assert_eq!(done["logs"][0]["grpcStatus"], "7");
        assert_eq!(done["errors"], 1);
        assert!(!done.to_string().contains("private"));
        let response = Response::new(Body::from("unread"));
        drop(measure_response(start(&metrics), response));
        let cancelled = metrics.snapshot();
        assert_eq!(cancelled["logs"][0]["grpcStatus"], "cancelled");
        assert_eq!(cancelled["logs"][0]["status"], 499);
        assert_eq!(cancelled["grpc"]["errors"], 2);
        assert_eq!(cancelled["bytesOut"], 3);
    }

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
