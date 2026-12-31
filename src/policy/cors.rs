//! Origins are selected from an explicit list or a non-credentialed wildcard. A preflight is answered locally and cannot invoke an upstream action.
use crate::model::{Policy, Route};
use axum::{
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header::*},
    response::{IntoResponse, Response},
};

pub(super) fn enabled(p: &Policy) -> bool {
    !p.cors_origin.is_empty() || !p.cors_origins.is_empty()
}

pub(super) fn origins(p: &Policy) -> &[String] {
    if p.cors_origin.is_empty() {
        &p.cors_origins
    } else {
        std::slice::from_ref(&p.cors_origin)
    }
}

fn allowed(p: &Policy, incoming: &HeaderValue) -> Option<HeaderValue> {
    if incoming.is_empty() {
        return None;
    }
    origins(p).iter().find_map(|candidate| {
        if candidate == "*" && !p.cors_credentials {
            Some(HeaderValue::from_static("*"))
        } else if candidate.as_bytes() == incoming.as_bytes() {
            Some(incoming.clone())
        } else {
            None
        }
    })
}

#[derive(Clone)]
struct RejectedPreflight;

#[derive(Clone)]
struct Preflight {
    method: HeaderValue,
    headers: Option<HeaderValue>,
}

fn single(headers: &HeaderMap, name: HeaderName) -> Result<Option<&HeaderValue>, StatusCode> {
    let mut values = headers.get_all(name).iter();
    let value = values.next();
    if values.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(value)
}

fn check(req: &Request, route: &Route, p: &Policy) -> Result<Preflight, StatusCode> {
    let incoming = single(req.headers(), ORIGIN)?.ok_or(StatusCode::BAD_REQUEST)?;
    if allowed(p, incoming).is_none() {
        return Err(StatusCode::FORBIDDEN);
    }
    let requested =
        single(req.headers(), ACCESS_CONTROL_REQUEST_METHOD)?.ok_or(StatusCode::BAD_REQUEST)?;
    let method = Method::from_bytes(requested.as_bytes()).map_err(|_| StatusCode::BAD_REQUEST)?;
    if matches!(method, Method::CONNECT | Method::TRACE)
        || (!route.methods.is_empty()
            && !route
                .methods
                .iter()
                .any(|m| m.eq_ignore_ascii_case(method.as_str())))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let fields = single(req.headers(), ACCESS_CONTROL_REQUEST_HEADERS)?;
    if let Some(names) = fields {
        let names = names.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
        if names.len() > 2048 {
            return Err(StatusCode::BAD_REQUEST);
        }
        for requested in names.split(',').map(str::trim) {
            if requested == "*" || HeaderName::from_bytes(requested.as_bytes()).is_err() {
                return Err(StatusCode::BAD_REQUEST);
            }
            if !p.cors_headers.is_empty()
                && !p
                    .cors_headers
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(requested))
            {
                return Err(StatusCode::FORBIDDEN);
            }
        }
    }
    Ok(Preflight {
        method: requested.clone(),
        headers: fields.cloned(),
    })
}

pub(super) fn preflight(req: &Request, route: &Route, p: &Policy) -> Option<Response> {
    if req.method() != Method::OPTIONS || !req.headers().contains_key(ACCESS_CONTROL_REQUEST_METHOD)
    {
        return None;
    }
    Some(match check(req, route, p) {
        Ok(meta) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            response.extensions_mut().insert(meta);
            response
        }
        Err(status) => {
            let mut response = status.into_response();
            response.extensions_mut().insert(RejectedPreflight);
            response
        }
    })
}

pub(super) fn respond(
    res: &mut Response,
    policy: &Policy,
    incoming: Option<&HeaderValue>,
) -> Result<(), ()> {
    let rejected = res.extensions_mut().remove::<RejectedPreflight>().is_some();
    let preflight = res.extensions_mut().remove::<Preflight>();
    let h = res.headers_mut();
    for field in [
        ACCESS_CONTROL_ALLOW_CREDENTIALS,
        ACCESS_CONTROL_ALLOW_HEADERS,
        ACCESS_CONTROL_ALLOW_METHODS,
        ACCESS_CONTROL_ALLOW_ORIGIN,
        ACCESS_CONTROL_MAX_AGE,
        ACCESS_CONTROL_EXPOSE_HEADERS,
    ] {
        h.remove(field);
    }
    h.remove("access-control-allow-private-network");
    // Vary even for absent or rejected origins. Preserve upstream Vary fields.
    let preflight_request = rejected || preflight.is_some();
    let vary = if preflight_request {
        "Origin, Access-Control-Request-Method, Access-Control-Request-Headers"
    } else {
        "Origin"
    };
    h.try_append(VARY, HeaderValue::from_static(vary))
        .map_err(|_| ())?;
    if rejected {
        return Ok(());
    }
    let Some(origin) = incoming.and_then(|v| allowed(policy, v)) else {
        return Ok(());
    };
    h.try_insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin)
        .map_err(|_| ())?;
    if policy.cors_credentials {
        h.try_insert(
            ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        )
        .map_err(|_| ())?;
    }
    if let Some(meta) = preflight {
        h.try_insert(ACCESS_CONTROL_ALLOW_METHODS, meta.method)
            .map_err(|_| ())?;
        if let Some(fields) = meta.headers {
            h.try_insert(ACCESS_CONTROL_ALLOW_HEADERS, fields)
                .map_err(|_| ())?;
        }
        if policy.cors_max_age > 0 {
            h.try_insert(
                ACCESS_CONTROL_MAX_AGE,
                HeaderValue::from(policy.cors_max_age),
            )
            .map_err(|_| ())?;
        }
    }
    Ok(())
}
