use axum::http::{
    HeaderMap, HeaderName, HeaderValue,
    header::{CONNECTION, TE, UPGRADE},
};
use std::net::SocketAddr;

fn has_token(headers: &HeaderMap, name: HeaderName, needle: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case(needle))
}

pub(super) fn is_websocket(headers: &HeaderMap) -> bool {
    has_token(headers, CONNECTION, "upgrade") && has_token(headers, UPGRADE, "websocket")
}

/// Remove each connection-scoped field, including names from repeated Connection headers.
/// If upgrading, rebuild only the negotiated WebSocket pair, never arbitrary hop fields.
pub(super) fn strip_hop(headers: &mut HeaderMap, ws: bool) {
    let names: Vec<_> = headers
        .get_all(CONNECTION)
        .iter()
        .flat_map(|value| value.as_bytes().split(|b| *b == b','))
        .filter_map(|token| HeaderName::from_bytes(token.trim_ascii()).ok())
        .collect();
    for name in names {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "http2-settings",
    ] {
        headers.remove(name);
    }
    if ws {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
    }
}

/// Until a trusted proxy boundary is configured, the socket peer is the only trusted hop.
pub(super) fn prepare(
    headers: &mut HeaderMap,
    host: Option<&str>,
    peer: SocketAddr,
    secure: bool,
    ws: bool,
) -> anyhow::Result<()> {
    let trailers = has_token(headers, TE, "trailers");
    strip_hop(headers, ws);
    if trailers && !ws {
        headers.insert(TE, HeaderValue::from_static("trailers"));
    }
    for name in [
        "host",
        "forwarded",
        "x-real-ip",
        "true-client-ip",
        "cf-connecting-ip",
    ] {
        headers.remove(name);
    }
    let untrusted: Vec<_> = headers
        .keys()
        .filter(|name| name.as_str().starts_with("x-forwarded-"))
        .cloned()
        .collect();
    for name in untrusted {
        headers.remove(name);
    }
    let ip = HeaderValue::from_str(&peer.ip().to_string())?;
    headers.insert("x-real-ip", ip.clone());
    headers.insert("x-forwarded-for", ip);
    headers.insert(
        "x-forwarded-proto",
        HeaderValue::from_static(if secure { "https" } else { "http" }),
    );
    if let Some(host) = host {
        headers.insert("x-forwarded-host", HeaderValue::from_str(host)?);
    }
    Ok(())
}
