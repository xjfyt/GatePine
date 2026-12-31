//! Per-listener HTTP proxy trust. A direct peer outside the configured
//! networks cannot change the address used for authorization or forwarding.
use super::{Networks, parse};
use crate::model::Listener;
use anyhow::{Context, Result, ensure};
use http::{HeaderMap, StatusCode};
use std::net::{IpAddr, SocketAddr};

const MAX_PROXIES: usize = 64;
const MAX_HOPS: usize = 16;
const MAX_BYTES: usize = 1024;

pub(crate) fn validate_trusted_proxies(listener: &Listener) -> Result<()> {
    if !listener.trusted_proxies.is_empty() {
        TrustedProxies::compile(listener)?;
    }
    Ok(())
}

pub(crate) struct TrustedProxies(Networks);

impl TrustedProxies {
    pub(crate) fn compile(listener: &Listener) -> Result<Self> {
        let id = &listener.id;
        ensure!(
            matches!(listener.protocol.as_str(), "http" | "https"),
            "监听 {id} 仅 HTTP 或 HTTPS 可启用可信代理"
        );
        ensure!(
            listener.trusted_proxies.len() <= MAX_PROXIES,
            "监听 {id} 的可信代理最多允许 {MAX_PROXIES} 项"
        );
        let mut rules = Vec::with_capacity(listener.trusted_proxies.len());
        for (i, item) in listener.trusted_proxies.iter().enumerate() {
            rules.push(parse(item).with_context(|| {
                format!("监听 {id} 的可信代理第 {} 项不是有效的 IP 或 CIDR", i + 1)
            })?);
        }
        // Check after merging, so e.g. two complementary /1s also fail.
        let networks = Networks::new(rules);
        ensure!(
            networks.0.iter().all(|net| net.prefix_len() > 0),
            "监听 {id} 的可信代理不能覆盖全部 IPv4 或 IPv6 地址"
        );
        Ok(Self(networks))
    }

    pub(crate) fn resolve(
        &self,
        peer: SocketAddr,
        headers: &HeaderMap,
    ) -> Result<SocketAddr, StatusCode> {
        if !self.0.contains(peer.ip().to_canonical()) {
            return Ok(peer);
        }

        // Repeated fields form one ordered list. Walk the values in reverse
        // without copying or concatenating them. The untrusted prefix cannot
        // affect the chosen address but must still meet the format and limits.
        let mut bytes = 0;
        let mut hops = 0;
        let mut selected = None;
        let mut trusted = true;
        for field in headers.get_all("x-forwarded-for").iter().rev() {
            bytes += field.len();
            if bytes > MAX_BYTES {
                return Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
            }
            let line = field.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
            for hop in line.rsplit(',') {
                hops += 1;
                if hops > MAX_HOPS {
                    return Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
                }
                let ip = hop
                    .trim_ascii()
                    .parse::<IpAddr>()
                    .map_err(|_| StatusCode::BAD_REQUEST)?
                    .to_canonical();
                if trusted {
                    selected = Some(ip);
                    trusted = self.0.contains(ip);
                }
            }
        }
        // Do not authorize a request with missing provenance under the
        // proxy's own IP. X-Forwarded-For carries no client port.
        Ok(SocketAddr::new(
            selected.ok_or(StatusCode::BAD_REQUEST)?,
            peer.port(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{index::Index, model::Config};
    use http::HeaderValue;

    fn listener(protocol: &str, trusted: &[&str]) -> Listener {
        Listener {
            id: "edge".into(),
            protocol: protocol.into(),
            trusted_proxies: trusted.iter().map(|item| (*item).to_owned()).collect(),
            ..Default::default()
        }
    }

    fn headers(lines: &[&str]) -> HeaderMap {
        let mut result = HeaderMap::new();
        for &line in lines {
            result.append("x-forwarded-for", line.parse().unwrap());
        }
        result
    }

    #[test]
    fn validate_address_families_protocols_and_limits() {
        for protocol in ["http", "https"] {
            let validate = |rules: &[&str]| validate_trusted_proxies(&listener(protocol, rules));
            assert!(validate(&["10.0.0.0/8", "2001:db8::4", "::ffff:192.0.2.0/120"]).is_ok());
            assert!(validate(&["10.2.3.4"; MAX_PROXIES]).is_ok());
            assert!(validate(&["10.2.3.4"; MAX_PROXIES + 1]).is_err());
            for bad in [
                "",
                "*",
                "host",
                "0.0.0.0/0",
                "::/0",
                "::ffff:192.0.2.7/96",
                "::ffff:192.0.2.7/95",
                "10.0.0.1/33",
                "2001:db8::/129",
            ] {
                assert!(validate(&[bad]).is_err(), "{bad}");
            }
            assert!(validate(&["0.0.0.0/1", "128.0.0.0/1"]).is_err());
            assert!(validate(&["::/1", "8000::/1"]).is_err());
        }
        for protocol in ["tcp", "tls", "udp"] {
            assert!(validate_trusted_proxies(&listener(protocol, &[])).is_ok());
            assert!(validate_trusted_proxies(&listener(protocol, &["127.0.0.1"])).is_err());
        }
    }

    #[test]
    fn unconfigured_and_untrusted_peers_do_not_require_or_parse_headers() {
        let peer = "[::ffff:192.0.2.9]:4567".parse().unwrap();
        let invalid = headers(&["unknown"]);
        let index = Index::new(&Config {
            listeners: vec![listener("https", &["198.51.100.0/24"])],
            ..Default::default()
        });
        for name in ["edge", "other"] {
            assert_eq!(index.resolve_peer(name, peer, &invalid), Ok(peer));
        }
        let invalid_index = Index::new(&Config {
            listeners: vec![listener("http", &["invalid"])],
            ..Default::default()
        });
        assert_eq!(
            invalid_index.resolve_peer("edge", peer, &invalid),
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        );
    }

    #[test]
    fn addresses_are_canonical_across_lines_and_mapped_hops() {
        let trust =
            TrustedProxies::compile(&listener("https", &["192.0.2.0/24", "2001:db8::2"])).unwrap();
        for peer in ["[::ffff:192.0.2.1]:8249", "[2001:db8::2]:8249"] {
            for (lines, expected) in [
                (vec!["2001:db8::4, 2001:db8::2"], "[2001:db8::4]:8249"),
                (
                    vec!["198.51.100.5", "203.0.113.8, ::ffff:192.0.2.2", "192.0.2.1"],
                    "203.0.113.8:8249",
                ),
                (
                    vec!["::ffff:198.51.100.6", "2001:db8::2, 192.0.2.1"],
                    "198.51.100.6:8249",
                ),
                (vec!["192.0.2.7,\t192.0.2.8"], "192.0.2.7:8249"),
            ] {
                assert_eq!(
                    trust.resolve(peer.parse().unwrap(), &headers(&lines)),
                    Ok(expected.parse().unwrap())
                );
            }
        }
    }

    #[test]
    fn trusted_peer_requires_valid_bounded_chain() {
        let trust = TrustedProxies::compile(&listener("http", &["127.0.0.1"])).unwrap();
        let resolve = |h: &HeaderMap| trust.resolve("127.0.0.1:7777".parse().unwrap(), h);
        let bad = Err(StatusCode::BAD_REQUEST);
        let large = Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
        assert_eq!(resolve(&HeaderMap::new()), bad);
        for value in [
            "",
            " ",
            "ip",
            "192.0.2.1,",
            ",192.0.2.1",
            "192.0.2.1:80",
            "[::1]",
            "fe80::1%3",
            "192.0.2.1/32",
            "unknown, 192.0.2.9",
        ] {
            assert_eq!(resolve(&headers(&[value])), bad, "{value}");
        }
        let mut h = HeaderMap::new();
        h.append("x-forwarded-for", HeaderValue::from_bytes(b"\xf0").unwrap());
        assert_eq!(resolve(&h), bad);
        assert!(resolve(&headers(&["::1"; MAX_HOPS])).is_ok());
        assert_eq!(resolve(&headers(&["::1"; MAX_HOPS + 1])), large);
        let value = format!("{:>width$}", "::1", width = MAX_BYTES / 2);
        assert!(resolve(&headers(&[&value, &value])).is_ok());
        assert_eq!(resolve(&headers(&[&value, &format!(" {value}")])), large);
    }
}
