//! Source restrictions are attached to the service, independently of HTTP
//! policies. HTTP can resolve an address at a configured proxy boundary.
//! All other transports use the socket peer directly.
mod trusted;
use crate::model::Service;
use anyhow::{Context, Result, ensure};
use ipnet::IpNet;
use std::net::IpAddr;
pub(crate) use trusted::{TrustedProxies, validate_trusted_proxies};

const MAX_RULES: usize = 256;

pub(crate) fn parse(rule: &str) -> Option<IpNet> {
    if let Ok(addr) = rule.parse::<IpAddr>() {
        return Some(addr.to_canonical().into());
    }
    let net = rule.parse::<IpNet>().ok()?;
    // A dual-stack listener and a native IPv4 listener must see the same
    // peer. Rules wholly within ::ffff:0:0/96 use IPv4 prefix lengths.
    if let IpNet::V6(v6) = net
        && let Some(addr) = v6.addr().to_ipv4_mapped()
    {
        return IpNet::new(addr.into(), v6.prefix_len().checked_sub(96)?).ok();
    }
    Some(net)
}

fn entries(svc: &Service, allow: bool) -> Result<Vec<IpNet>> {
    let (rules, kind) = if allow {
        (&svc.allow_ips, "白名单")
    } else {
        (&svc.deny_ips, "黑名单")
    };
    ensure!(
        rules.len() <= MAX_RULES,
        "服务 {} 的 IP {kind}最多允许 {MAX_RULES} 项",
        svc.id
    );
    rules
        .iter()
        .enumerate()
        .map(|(i, rule)| {
            parse(rule).with_context(|| {
                format!(
                    "服务 {} 的 IP {kind}第 {} 项不是有效的 IP 或 CIDR",
                    svc.id,
                    i + 1
                )
            })
        })
        .collect()
}

pub fn validate(svc: &Service) -> Result<()> {
    entries(svc, true)?;
    entries(svc, false)?;
    Ok(())
}

struct Networks(Box<[IpNet]>);

impl Networks {
    fn new(mut rules: Vec<IpNet>) -> Self {
        if rules.len() > 1 {
            // The resulting ranges are disjoint, so a peer can only fall
            // into the last range whose lower bound is <= the peer.
            rules = IpNet::aggregate(&rules);
            rules.sort_unstable_by_key(IpNet::network);
        }
        Self(rules.into_boxed_slice())
    }

    fn contains(&self, peer: IpAddr) -> bool {
        let i = self.0.partition_point(|net| net.network() <= peer);
        i > 0 && self.0[i - 1].contains(&peer)
    }
}

pub struct Acl {
    allow: Networks,
    deny: Networks,
}

impl Acl {
    pub(crate) fn from_rules(allow: &[String], deny: &[String]) -> Option<Self> {
        let compile = |rules: &[String]| {
            rules
                .iter()
                .map(|rule| parse(rule))
                .collect::<Option<Vec<_>>>()
                .map(Networks::new)
        };
        Some(Self {
            allow: compile(allow)?,
            deny: compile(deny)?,
        })
    }

    pub fn compile(svc: &Service) -> Result<Self> {
        Ok(Self {
            allow: Networks::new(entries(svc, true)?),
            deny: Networks::new(entries(svc, false)?),
        })
    }

    pub fn allows(&self, peer: IpAddr) -> bool {
        let peer = peer.to_canonical();
        !self.deny.contains(peer) && (self.allow.0.is_empty() || self.allow.contains(peer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(allow: &[&str], deny: &[&str]) -> Service {
        Service {
            id: "db".into(),
            allow_ips: allow.iter().map(|s| s.to_string()).collect(),
            deny_ips: deny.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn empty_allow_list_and_deny_precedence() {
        let addr = "192.0.2.30".parse().unwrap();
        let open = Acl::compile(&service(&[], &[])).unwrap();
        assert!(open.allows(addr));
        let blocked = Acl::compile(&service(&[], &["192.0.2.30"])).unwrap();
        assert!(!blocked.allows(addr));
        assert!(blocked.allows("2001:db8::1".parse().unwrap()));
        let both = Acl::compile(&service(
            &["192.0.2.30", "192.0.2.0/24", "2001:db8::/32"],
            &["192.0.2.0/27", "2001:db8::1"],
        ))
        .unwrap();
        assert!(!both.allows(addr));
        assert!(both.allows("192.0.2.32".parse().unwrap()));
        assert!(!both.allows("198.51.100.10".parse().unwrap()));
        assert!(both.allows("2001:db8::2".parse().unwrap()));
        assert!(!both.allows("2001:db8::1".parse().unwrap()));
        assert!(!both.allows("2001:db9::1".parse().unwrap()));
    }

    #[test]
    fn native_and_mapped_peers_have_identical_results() {
        let rules = Acl::compile(&service(
            &["::ffff:192.0.2.0/120", "2001:db8::1"],
            &["192.0.2.4", "::ffff:192.0.2.5", "::ffff:192.0.2.16/124"],
        ))
        .unwrap();
        for (last, allowed) in [
            (0, true),
            (4, false),
            (5, false),
            (16, false),
            (31, false),
            (255, true),
        ] {
            let ip = std::net::Ipv4Addr::new(192, 0, 2, last);
            assert_eq!(rules.allows(ip.into()), allowed);
            assert_eq!(rules.allows(ip.to_ipv6_mapped().into()), allowed);
        }
    }

    #[test]
    fn allow_and_deny_have_separate_limits() {
        let full = ["10.0.0.0/8"; MAX_RULES];
        assert!(validate(&service(&full, &full)).is_ok());
        let over = ["10.0.0.0/8"; MAX_RULES + 1];
        assert!(validate(&service(&over, &[])).is_err());
        assert!(validate(&service(&[], &over)).is_err());
        for bad in [
            "",
            "localhost",
            "192.0.2.1/33",
            "2001:db8::/129",
            "::ffff:192.0.2.1/24",
        ] {
            assert!(validate(&service(&[bad], &[])).is_err());
            assert!(validate(&service(&[], &[bad])).is_err());
        }
    }
}
