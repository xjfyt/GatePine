//! HTTPS listener snapshots. Handshakes never read files or parse certificates.
mod files;
mod material;
mod renewal;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use rustls::ServerConfig;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_rustls::TlsAcceptor;

use crate::model::{Certificate, Config};
use material::Pair;

#[allow(
    deprecated,
    reason = "GatePine currently builds rustls with the ring provider only"
)]
pub(crate) fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    static PROVIDER: std::sync::OnceLock<Arc<rustls::crypto::CryptoProvider>> =
        std::sync::OnceLock::new();
    Arc::clone(PROVIDER.get_or_init(|| Arc::new(rustls::crypto::ring::default_provider())))
}

// Keep a typed reference to the exact SNI resolver installed in rustls.
// Reading a site's validity must not reload a possibly rotated file or
// maintain a second copy of the certificate name index.
struct ListenerTls {
    acceptor: TlsAcceptor,
    resolver: Arc<Resolver>,
}

pub struct TlsIndex(HashMap<String, ListenerTls>);

impl TlsIndex {
    pub fn get(&self, listener_id: &str) -> Option<TlsAcceptor> {
        Some(self.0.get(listener_id)?.acceptor.clone())
    }

    pub(crate) fn certificate_times(
        &self,
        listener_id: &str,
        host: &str,
    ) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let pair = self.0.get(listener_id)?.resolver.find(host)?;
        Some((pair.summary.starts, pair.summary.expires))
    }
}

#[derive(Default)]
struct Resolver {
    names: HashMap<String, Arc<Pair>>,
    no_sni: Option<Arc<Pair>>,
}

impl fmt::Debug for Resolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resolver")
            .field("names", &self.names.len())
            .finish()
    }
}

impl Resolver {
    fn find(&self, host: &str) -> Option<&Arc<Pair>> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.names.get(&host).or_else(|| {
            let (_, suffix) = host.split_once('.')?;
            self.names.get(&format!("*.{suffix}"))
        })
    }

    fn add(&mut self, pair: &Arc<Pair>) -> Result<()> {
        for name in &pair.summary.names {
            ensure!(
                self.names.insert(name.clone(), Arc::clone(pair)).is_none(),
                "监听器的证书存在重复 SAN {name}"
            );
        }
        Ok(())
    }
}

impl ResolvesServerCert for Resolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let pair = match hello.server_name() {
            Some(name) => self.find(name)?,
            None => self.no_sni.as_ref()?,
        };
        let now = Utc::now();
        (pair.summary.starts <= now && now < pair.summary.expires).then(|| Arc::clone(&pair.key))
    }
}

fn load(root: &Path, cert: &Certificate, remaining: &mut usize) -> Result<Pair> {
    let chain = files::read(root, &cert.cert_file, files::MAX_CHAIN)?;
    let key = files::read(root, &cert.key_file, files::MAX_KEY)?;
    *remaining = remaining
        .checked_sub(chain.len() + key.len())
        .context("配置中的证书链与私钥合计超过 32 MiB")?;
    material::pair(&chain, &key)
}

pub fn build(config: &Config, root: &Path) -> Result<TlsIndex> {
    // A configuration can refer to a file many times and each listener has its
    // own name index. Bound both the decoded material and the index fan-out.
    let mut remaining = 32 * 1024 * 1024;
    let mut bindings = 65_536usize;
    let mut certificates = HashMap::new();
    for cert in &config.certificates {
        let pair = load(root, cert, &mut remaining)
            .map_err(|err| anyhow::anyhow!("证书 {} 加载失败，{err}", cert.id))?;
        ensure!(
            certificates.insert(&cert.id, Arc::new(pair)).is_none(),
            "重复的证书 ID"
        );
    }
    let mut index = HashMap::new();
    for listener in config.listeners.iter().filter(|l| l.protocol == "https") {
        let mut resolver = Resolver::default();
        ensure!(
            !listener.certificate_ids.is_empty(),
            "HTTPS 监听器 {} 缺少证书",
            listener.id
        );
        for id in &listener.certificate_ids {
            let pair = certificates
                .get(id)
                .with_context(|| format!("证书 {id} 未配置"))?;
            bindings = bindings
                .checked_sub(pair.summary.names.len())
                .context("HTTPS 监听器绑定域名合计超过 65536")?;
            resolver.add(pair)?;
            if listener.certificate_ids.len() == 1 {
                resolver.no_sni = Some(Arc::clone(pair));
            }
        }
        for route in config
            .routes
            .iter()
            .filter(|r| r.listener_id == listener.id)
        {
            if route.host == "*" {
                continue;
            }
            let name = route.host.trim_start_matches('[').trim_end_matches(']');
            ensure!(
                name.parse::<IpAddr>().is_err() || resolver.no_sni.is_some(),
                "IP 地址路由 {} 需要独立的单证书监听器",
                route.id
            );
            ensure!(
                resolver.find(name).is_some(),
                "证书未覆盖路由 {} 的域名 {}",
                route.id,
                route.host
            );
        }
        let resolver = Arc::new(resolver);
        let mut server = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(resolver.clone());
        server.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        server.session_storage = rustls::server::ServerSessionMemoryCache::new(128);
        let acceptor = TlsAcceptor::from(Arc::new(server));
        index.insert(listener.id.clone(), ListenerTls { acceptor, resolver });
    }
    Ok(TlsIndex(index))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Upload {
    id: String,
    cert_pem: String,
    key_pem: String,
}

pub fn import(root: &Path, body: Value) -> Result<Certificate> {
    let upload: Upload = serde_json::from_value(body)
        .map_err(|_| anyhow::anyhow!("需要 id、certPem 和 keyPem 字符串"))?;
    let id = upload.id;
    ensure!(
        (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            && id != "."
            && id != "..",
        "无效的证书 ID"
    );
    let chain = upload.cert_pem.as_bytes();
    let key = upload.key_pem.as_bytes();
    material::pair(chain, key)?;
    files::save(root, id, chain, key)
}

// Reading the public chain is sufficient for the expiry dashboard. An unavailable
// file must not hide status information for the other configured certificates.
pub fn info(root: &Path, config: &Config) -> Result<Value> {
    let now = Utc::now();
    let mut rows: Vec<Value> = config
        .certificates
        .iter()
        .map(|cert| {
            let summary = files::read(root, &cert.cert_file, files::MAX_CHAIN)
                .and_then(|bytes| material::chain(&bytes))
                .and_then(|chain| material::inspect(&chain));
            match summary {
                Ok(item) => {
                    let left = (item.expires - now).num_seconds().div_euclid(86_400);
                    let status = if now >= item.expires {
                        "expired"
                    } else if item.starts > now {
                        "pending"
                    } else if left < 30 {
                        "expiring"
                    } else {
                        "valid"
                    };
                    json!({"id": cert.id, "subject": item.subject, "names": item.names,
                       "expiresAt": item.expires.to_rfc3339(), "daysLeft": left, "status": status})
                }
                Err(_) => json!({"id": cert.id, "subject": "证书不可用", "names": [],
                             "expiresAt": "", "daysLeft": 0, "status": "unavailable"}),
            }
        })
        .collect();
    renewal::enrich(&mut rows);
    Ok(Value::Array(rows))
}
