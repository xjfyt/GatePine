use axum::body::Bytes;
use axum::http::{
    HeaderMap, HeaderName, HeaderValue,
    header::{CONNECTION, TE, UPGRADE},
};
use std::net::{IpAddr, SocketAddr};

// HeaderMap inserts an owned name for a custom &str key. These names never
// change, so let every forwarded request share their static backing bytes.
const REAL_IP: HeaderName = HeaderName::from_static("x-real-ip");
const FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
const FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");

// Keep a single formatted address per worker. Always compare the socket IP
// first, including its address family. Only use the request's resolved address.
fn client_ip(peer: IpAddr) -> anyhow::Result<HeaderValue> {
    thread_local! {
        static LAST:std::cell::RefCell<Option<(IpAddr,HeaderValue)>>=const{std::cell::RefCell::new(None)};
    }
    LAST.with_borrow_mut(|slot| {
        if let Some((addr, header)) = slot
            && *addr == peer
        {
            return Ok(header.clone());
        }
        let header = HeaderValue::from_maybe_shared(Bytes::from(peer.to_string()))?;
        *slot = Some((peer, header.clone()));
        Ok(header)
    })
}

fn has_token(headers: &HeaderMap, name: HeaderName, needle: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case(needle))
}

pub(super) fn is_websocket(headers: &HeaderMap) -> bool {
    // Ordinary keep-alive requests rarely have Upgrade.
    has_token(headers, UPGRADE, "websocket") && has_token(headers, CONNECTION, "upgrade")
}

/// Remove each connection-scoped field, including names from repeated Connection headers.
/// If upgrading, rebuild only the negotiated WebSocket pair, never arbitrary hop fields.
pub(super) fn strip_hop(headers: &mut HeaderMap, ws: bool) {
    strip(headers, ws, false);
}

fn strip(headers: &mut HeaderMap, ws: bool, request: bool) {
    let names: Vec<_> = headers
        .get_all(CONNECTION)
        .iter()
        .flat_map(|value| value.as_bytes().split(|b| *b == b','))
        .map(<[u8]>::trim_ascii)
        .filter(|token| !token.eq_ignore_ascii_case(b"keep-alive"))
        .filter_map(|token| HeaderName::from_bytes(token).ok())
        .collect();
    for name in names {
        headers.remove(name);
    }
    // One pass over the usual small map also covers repeated field values.
    headers.retain(|name, _| {
        let name = name.as_str();
        let hop = matches!(
            name,
            "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "proxy-connection"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "http2-settings"
        );
        let identity = request
            && (matches!(
                name,
                "host" | "forwarded" | "x-real-ip" | "true-client-ip" | "cf-connecting-ip"
            ) || name.starts_with("x-forwarded-"));
        !hop && !identity
    });
    if ws {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
    }
}

/// Rebuild the forwarding fields from the resolved source and the actual
/// inbound connection. Never pass the original address chain to the service.
pub(super) fn prepare(
    headers: &mut HeaderMap,
    host: Option<HeaderValue>,
    peer: SocketAddr,
    secure: bool,
    ws: bool,
) -> anyhow::Result<()> {
    let trailers = has_token(headers, TE, "trailers");
    strip(headers, ws, true);
    if trailers && !ws {
        headers.insert(TE, HeaderValue::from_static("trailers"));
    }
    let ip = client_ip(peer.ip())?;
    headers.insert(REAL_IP, ip.clone());
    headers.insert(FORWARDED_FOR, ip);
    headers.insert(
        FORWARDED_PROTO,
        HeaderValue::from_static(if secure { "https" } else { "http" }),
    );
    if let Some(host) = host {
        headers.insert(FORWARDED_HOST, host);
    }
    Ok(())
}
