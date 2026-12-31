use super::*;
use crate::model::{Listener, Route};
use rcgen::{CertificateParams, KeyPair, date_time_ymd, generate_simple_self_signed};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use std::fs;
use tempfile::tempdir;
use tokio_rustls::TlsConnector;

fn upload(id: &str, names: &[&str]) -> Value {
    let names = names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let pair = generate_simple_self_signed(names).unwrap();
    json!({"id":id,"certPem":pair.cert.pem(),"keyPem":pair.signing_key.serialize_pem()})
}

fn config(certificates: Vec<Certificate>, host: &str) -> Config {
    let listener = Listener {
        id: "web".into(),
        protocol: "https".into(),
        certificate_ids: certificates.iter().map(|c| c.id.clone()).collect(),
        ..Default::default()
    };
    Config {
        listeners: vec![listener],
        certificates,
        routes: vec![Route {
            listener_id: "web".into(),
            host: host.into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn rotation_preserves_old_files_and_metadata_never_contains_keys() {
    let root = tempdir().unwrap();
    let a = import(root.path(), upload("site", &["www.example.org"])).unwrap();
    let b = import(root.path(), upload("site", &["www.example.org"])).unwrap();
    assert_ne!(a.key_file, b.key_file);
    assert_ne!(a.cert_file, b.cert_file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perm = fs::metadata(root.path().join(&a.key_file))
            .unwrap()
            .permissions();
        assert_eq!(perm.mode() & 0o777, 0o600);
    }
    for version in [a, b] {
        let config = config(vec![version], "www.example.org");
        assert!(build(&config, root.path()).unwrap().get("web").is_some());
        let data = info(root.path(), &config).unwrap();
        assert_eq!(data[0]["names"][0], "www.example.org");
        assert_eq!(data[0]["status"], "valid");
        assert!(!data.to_string().contains("PRIVATE KEY"));
        assert!(!data.to_string().contains(".key"));
        fs::remove_file(root.path().join(&config.certificates[0].cert_file)).unwrap();
        assert_eq!(
            info(root.path(), &config).unwrap()[0]["status"],
            "unavailable"
        );
    }
}

#[test]
fn bad_imports_are_rejected_before_writing() {
    let root = tempdir().unwrap();
    let mut mismatch = upload("id", &["www.example.org"]);
    mismatch["keyPem"] = upload("id", &["www.example.org"])["keyPem"].clone();
    let mut expired = CertificateParams::new(vec!["www.example.org".to_owned()]).unwrap();
    expired.not_after = date_time_ymd(2001, 1, 1);
    let key = KeyPair::generate().unwrap();
    let cert = expired.self_signed(&key).unwrap();
    let old = json!({"id":"id","certPem":cert.pem(),"keyPem":key.serialize_pem()});
    let sensitive = "invalid-secret-kept-private";
    for body in [
        old,
        mismatch,
        upload("../escape", &["www.example.org"]),
        json!({"id":"id","certPem":"bad","keyPem":sensitive}),
        json!({"id":"id","certPem":false,"keyPem":sensitive}),
    ] {
        let err = import(root.path(), body).unwrap_err();
        assert!(!format!("{err:#}").contains(sensitive));
    }
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn chain_must_be_in_order_and_signed_by_next_issuer() {
    let root = tempdir().unwrap();
    let mut ca = CertificateParams::new(Vec::new()).unwrap();
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let key = KeyPair::generate().unwrap();
    let real = ca.self_signed(&key).unwrap();
    let unrelated = ca.self_signed(&KeyPair::generate().unwrap()).unwrap();
    let issuer = rcgen::Issuer::new(ca, key);
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["site.example".into()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    let request = |chain: String| json!({"id":"site","certPem":chain,"keyPem":key.serialize_pem()});
    assert!(import(root.path(), request(real.pem() + &leaf.pem())).is_err());
    assert!(import(root.path(), request(leaf.pem() + &unrelated.pem())).is_err());
    assert!(import(root.path(), request(leaf.pem() + &real.pem())).is_ok());
}

#[test]
fn reject_escape_and_symlink() {
    let root = tempdir().unwrap();
    for path in [
        "../private.key",
        "/absolute",
        "child/other",
        "..",
        ".",
        "x\\y",
    ] {
        assert!(files::read(root.path(), path, 1024).is_err());
    }
    #[cfg(unix)]
    {
        let path = root.path().join("original.pem");
        fs::write(&path, "data").unwrap();
        std::os::unix::fs::symlink(path, root.path().join("link.pem")).unwrap();
        assert!(files::read(root.path(), "link.pem", 1024).is_err());
    }
}

#[test]
fn wildcard_san_covers_exactly_one_label() {
    let root = tempdir().unwrap();
    let cert = import(root.path(), upload("id", &["*.example.org"])).unwrap();
    let mut c = config(vec![cert], "a.example.org");
    for host in ["*.example.org", "WWW.EXAMPLE.ORG", "*"] {
        c.routes[0].host = host.into();
        assert!(build(&c, root.path()).is_ok());
    }
    for host in ["example.org", "www.eu.example.org", "elsewhere.example"] {
        c.routes[0].host = host.into();
        assert!(build(&c, root.path()).is_err());
    }
}

async fn handshake(listener: &TlsAcceptor, name: &str, trusted: &Value) -> Result<Vec<u8>> {
    let mut roots = RootCertStore::empty();
    let chain = material::chain(trusted["certPem"].as_str().unwrap().as_bytes())?;
    roots.add(chain[0].clone())?;
    let mut client = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    client.alpn_protocols = vec![b"http/1.1".to_vec(), b"h2".to_vec()];
    let connector = TlsConnector::from(Arc::new(client));
    let (a, b) = tokio::io::duplex(16 * 1024);
    let (_, client) = tokio::try_join!(
        listener.accept(a),
        connector.connect(ServerName::try_from(name.to_owned())?, b)
    )?;
    Ok(client
        .get_ref()
        .1
        .alpn_protocol()
        .context("missing ALPN")?
        .to_vec())
}

#[tokio::test]
async fn multi_sni_prefers_exact_and_rejects_unknown_and_missing_sni() {
    let root = tempdir().unwrap();
    let a = upload("fallback", &["*.example.org"]);
    let b = upload("specific", &["login.example.org"]);
    let certs = [a.clone(), b.clone()]
        .into_iter()
        .map(|v| import(root.path(), v).unwrap())
        .collect();
    let listener = build(&config(certs, "login.example.org"), root.path())
        .unwrap()
        .get("web")
        .unwrap();
    assert_eq!(
        handshake(&listener, "login.example.org", &b).await.unwrap(),
        b"h2"
    );
    assert_eq!(
        handshake(&listener, "www.example.org", &a).await.unwrap(),
        b"h2"
    );
    assert!(handshake(&listener, "other.example", &a).await.is_err());
    assert!(handshake(&listener, "127.0.0.1", &a).await.is_err());
}

#[tokio::test]
async fn ip_san_works_without_sni_on_single_cert_listener() {
    let root = tempdir().unwrap();
    let body = upload("ip", &["127.0.0.1"]);
    let cert = import(root.path(), body.clone()).unwrap();
    let listener = build(&config(vec![cert], "127.0.0.1"), root.path())
        .unwrap()
        .get("web")
        .unwrap();
    assert_eq!(
        handshake(&listener, "127.0.0.1", &body).await.unwrap(),
        b"h2"
    );
}

#[test]
fn duplicate_names_and_oversized_san_lists_are_rejected() {
    let root = tempdir().unwrap();
    let names = (0..257)
        .map(|n| format!("site-{n}.example.org"))
        .collect::<Vec<_>>();
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    assert!(import(root.path(), upload("overflow", &names)).is_err());
    let one = import(root.path(), upload("a", &["api.example.org"])).unwrap();
    let two = import(root.path(), upload("b", &["API.example.org"])).unwrap();
    let cfg = config(vec![one, two], "api.example.org");
    assert!(build(&cfg, root.path()).is_err());
}
