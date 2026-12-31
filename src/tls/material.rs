//! Validate the presented chain and its private key before accepting an import.
//! Trust in the issuing CA is still a decision made by each client.
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, ensure};
use chrono::{DateTime, Utc};
use rustls::client::verify_server_name;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::server::ParsedCertificate;
use rustls::sign::CertifiedKey;
use x509_parser::prelude::{GeneralName, X509Certificate, parse_x509_certificate};

use super::files;

pub(super) struct Summary {
    pub subject: String,
    pub names: Vec<String>,
    pub expires: DateTime<Utc>,
    pub starts: DateTime<Utc>,
}

pub(super) struct Pair {
    pub key: Arc<CertifiedKey>,
    pub summary: Summary,
}

pub(super) fn chain(bytes: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    ensure!(bytes.len() <= files::MAX_CHAIN, "证书链超过 1 MiB");
    let pem = std::str::from_utf8(bytes).map_err(|_| anyhow!("证书必须是 PEM 文本"))?;
    let count = pem.matches("-----BEGIN ").count();
    ensure!(
        (1..=12).contains(&count) && count == pem.matches("-----BEGIN CERTIFICATE-----").count(),
        "证书文件只可包含 1 至 12 张 PEM 证书"
    );
    let certs = rustls_pemfile::certs(&mut &bytes[..])
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|_| anyhow!("无法解析 PEM 证书"))?;
    ensure!(certs.len() == count, "证书链不完整");
    Ok(certs)
}

fn names(leaf: &X509Certificate<'_>, der: &CertificateDer<'_>) -> Result<Vec<String>> {
    let parsed = ParsedCertificate::try_from(der)?;
    let san = leaf
        .subject_alternative_name()?
        .context("服务器证书没有 SAN")?;
    ensure!(
        san.value.general_names.len() <= 256,
        "单张证书的 SAN 数量不能超过 256"
    );
    let mut entries = Vec::new();
    for name in &san.value.general_names {
        let value = match name {
            GeneralName::DNSName(name) => name.to_ascii_lowercase(),
            &GeneralName::IPAddress(&[a, b, c, d]) => Ipv4Addr::new(a, b, c, d).to_string(),
            GeneralName::IPAddress(bytes) if bytes.len() == 16 => {
                Ipv6Addr::from(<[u8; 16]>::try_from(*bytes)?).to_string()
            }
            _ => continue,
        };
        // Validate wildcard DNS-IDs against a single concrete label, using
        // the same name verifier as rustls clients.
        let probe = value.replacen("*.", "gatepine-check.", 1);
        let server = ServerName::try_from(probe.as_str()).context("无效的证书域名")?;
        verify_server_name(&parsed, &server).context("证书域名不符合 TLS 规范")?;
        entries.push(value);
    }
    entries.sort_unstable();
    entries.dedup();
    ensure!(
        !entries.is_empty(),
        "证书没有可用于 HTTPS 的 DNS 或 IP 地址"
    );
    Ok(entries)
}

pub(super) fn inspect(certs: &[CertificateDer<'_>]) -> Result<Summary> {
    let parsed = certs
        .iter()
        .map(|der| {
            let (trailing, cert) =
                parse_x509_certificate(der).map_err(|_| anyhow!("无法解析 X.509 证书"))?;
            ensure!(trailing.is_empty(), "证书末尾含多余数据");
            Ok(cert)
        })
        .collect::<Result<Vec<_>>>()?;
    let leaf = parsed.first().context("缺少服务器证书")?;
    ensure!(!leaf.is_ca(), "首张证书必须是服务器证书");
    if let Some(eku) = leaf.extended_key_usage()? {
        ensure!(
            eku.value.server_auth || eku.value.any,
            "证书用途不包含服务器认证"
        );
    }
    if let Some(ku) = leaf.key_usage()? {
        ensure!(ku.value.digital_signature(), "服务器证书不允许数字签名");
    }
    for pair in parsed.windows(2) {
        let (child, issuer) = (&pair[0], &pair[1]);
        ensure!(
            child.issuer() == issuer.subject() && issuer.is_ca(),
            "证书链顺序错误或签发者不是 CA"
        );
        if let Some(ku) = issuer.key_usage()? {
            ensure!(ku.value.key_cert_sign(), "签发者没有证书签名权限");
        }
        child
            .verify_signature(Some(issuer.public_key()))
            .context("证书链签名验证失败")?;
    }
    let end = parsed
        .iter()
        .map(|c| c.validity().not_after.timestamp())
        .min()
        .context("缺少有效期")?;
    let start = parsed
        .iter()
        .map(|c| c.validity().not_before.timestamp())
        .max()
        .context("缺少有效期")?;
    Ok(Summary {
        names: names(leaf, &certs[0])?,
        subject: leaf.subject().to_string(),
        expires: DateTime::from_timestamp(end, 0).context("失效时间无效")?,
        starts: DateTime::from_timestamp(start, 0).context("生效时间无效")?,
    })
}

pub(super) fn pair(cert_bytes: &[u8], key_bytes: &[u8]) -> Result<Pair> {
    let certs = chain(cert_bytes)?;
    let summary = inspect(&certs)?;
    let now = Utc::now();
    ensure!(summary.starts <= now, "证书链尚未生效");
    ensure!(summary.expires > now, "证书链已过期");
    ensure!(key_bytes.len() <= files::MAX_KEY, "私钥超过 64 KiB");
    let pem = std::str::from_utf8(key_bytes).map_err(|_| anyhow!("私钥必须是 PEM 文本"))?;
    ensure!(
        pem.matches("-----BEGIN ").count() == 1,
        "仅支持单个未加密的 PEM 私钥"
    );
    let key = rustls_pemfile::private_key(&mut &key_bytes[..])
        .map_err(|_| anyhow!("无法解析 PEM 私钥"))?
        .context("未找到支持的私钥格式")?;
    let key = CertifiedKey::from_der(certs, key, &super::provider())
        .map_err(|_| anyhow!("私钥无效或与服务器证书不匹配"))?;
    key.keys_match()
        .map_err(|_| anyhow!("无法确认私钥与服务器证书匹配"))?;
    Ok(Pair {
        key: Arc::new(key),
        summary,
    })
}
