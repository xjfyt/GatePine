//! Fixed origins only. A preflight is answered locally and cannot invoke an upstream action.
use crate::model::Route;
use axum::{
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header::*},
    response::{IntoResponse, Response},
};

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

fn check(req: &Request, route: &Route, origin: &str) -> Result<Preflight, StatusCode> {
    let incoming = single(req.headers(), ORIGIN)?.ok_or(StatusCode::BAD_REQUEST)?;
    if (origin != "*" && incoming != origin) || incoming.is_empty() {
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
        if names.len() > 2048
            || names
                .split(',')
                .any(|s| HeaderName::from_bytes(s.trim().as_bytes()).is_err())
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    Ok(Preflight {
        method: requested.clone(),
        headers: fields.cloned(),
    })
}

pub(super) fn preflight(req: &Request, route: &Route, origin: &str) -> Option<Response> {
    if req.method() != Method::OPTIONS || !req.headers().contains_key(ACCESS_CONTROL_REQUEST_METHOD)
    {
        return None;
    }
    Some(match check(req, route, origin) {
        Ok(meta) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            response.extensions_mut().insert(meta);
            response
        }
        Err(status) => status.into_response(),
    })
}

pub(super) fn respond(res: &mut Response, origin: &str) -> Result<(), ()> {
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
    h.try_insert(
        ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_str(origin).map_err(|_| ())?,
    )
    .map_err(|_| ())?;
    if let Some(meta) = preflight {
        h.try_insert(ACCESS_CONTROL_ALLOW_METHODS, meta.method)
            .map_err(|_| ())?;
        if let Some(fields) = meta.headers {
            h.try_insert(ACCESS_CONTROL_ALLOW_HEADERS, fields)
                .map_err(|_| ())?;
        }
        h.try_append(
            VARY,
            HeaderValue::from_static(
                "Origin, Access-Control-Request-Method, Access-Control-Request-Headers",
            ),
        )
        .map_err(|_| ())?;
    }
    Ok(())
}
