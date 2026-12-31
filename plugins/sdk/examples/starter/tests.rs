use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

fn request() -> Authorize {
    Authorize {
        version: 1,
        request_id: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
        revision: 7,
        policy: "team-access".into(),
        route: "demo".into(),
        method: "GET".into(),
        consumer_policy: None,
        consumer: None,
        bearer: Some("fixture-only".into()),
        report: true,
    }
}

fn cancelled() -> Finish {
    let auth = request();
    Finish {
        version: auth.version,
        request_id: auth.request_id,
        revision: auth.revision,
        policy: auth.policy,
        route: auth.route,
        consumer_policy: None,
        consumer: None,
        status: 499,
        bytes_in: 0,
        bytes_out: 1,
        usage: None,
    }
}

#[tokio::test]
async fn disconnected_backend_never_allows_or_acknowledges() {
    let plugin = Access(Company);
    assert_eq!(
        plugin.authorize(&request()).await.unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
    assert_eq!(
        plugin.finish(cancelled()).await.unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
}

#[derive(Default)]
struct Fake {
    calls: AtomicUsize,
}

impl Accounts for Fake {
    async fn authenticate_and_reserve(&self, request: &Authorize) -> io::Result<Decision> {
        self.calls.fetch_add(1, Relaxed);
        Ok(if request.route == "demo" {
            Decision::Allow
        } else {
            Decision::Limited
        })
    }

    async fn settle(&self, report: Finish) -> io::Result<()> {
        assert_eq!(report.request_id, request().request_id);
        assert_eq!(report.revision, 7);
        assert_eq!(report.status, 499);
        assert!(report.usage.is_none());
        Ok(())
    }
}

#[tokio::test]
async fn declared_requirements_are_enforced_before_calling_accounts() {
    let plugin = Access(Fake::default());
    assert_eq!(
        Access::<Fake>::CAPABILITIES,
        Some(Capabilities {
            credential: Credential::Bearer,
            requires_consumer: false,
            report: ReportMode::Required,
        })
    );
    let mut auth = request();
    auth.report = false;
    assert!(plugin.authorize(&auth).await.is_err());
    auth.report = true;
    auth.bearer = None;
    assert_eq!(
        plugin.authorize(&auth).await.unwrap(),
        Decision::Unauthorized
    );
    assert_eq!(plugin.0.calls.load(Relaxed), 0);
    assert_eq!(plugin.authorize(&request()).await.unwrap(), Decision::Allow);
    let mut limited = request();
    limited.request_id = "00000000-0000-4000-8000-000000000002".parse().unwrap();
    limited.route = "over-quota".into();
    assert_eq!(plugin.authorize(&limited).await.unwrap(), Decision::Limited);
    plugin.finish(cancelled()).await.unwrap();
}

#[tokio::test]
async fn stalled_backend_returns_a_timeout() {
    let error = bounded::<()>(std::future::pending()).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

#[tokio::test]
async fn installed_declaration_matches_and_socket_is_removed() -> io::Result<()> {
    use std::{fs, os::unix::fs::DirBuilderExt};

    // Do not reuse a directory or remove any pre-existing file.
    let dir = env::temp_dir().join(format!("gp-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let socket = dir.join("team.sock");
    let mut description = None;
    let result = serve(&socket, Access(Company), async {
        // The SDK polls shutdown after binding. No readiness sleep needed.
        description = Some(gatepine_plugin_sdk::describe(&socket).await);
    })
    .await;
    fs::remove_dir(dir)?;
    result?;
    let info = description.expect("local check must run")?;
    assert_eq!(info.version, 1);
    assert_eq!(Some(info.capabilities), Access::<Company>::CAPABILITIES);
    Ok(())
}
