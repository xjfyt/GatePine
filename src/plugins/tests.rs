use super::*;
use crate::model::Policy;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};
use tempfile::TempDir;
use tokio::{
    io::AsyncReadExt,
    net::{UnixListener, UnixStream},
};

mod publication;

fn private_dir() -> TempDir {
    // Keep the path short even on systems with a long per-user TMPDIR.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn fixture() -> (TempDir, Host, PluginBinding, UnixListener) {
    let dir = private_dir();
    let host = Host::open(dir.path().into()).unwrap();
    let binding = PluginBinding {
        id: "test-v1".into(),
        report: true,
        ..Default::default()
    };
    let listener = UnixListener::bind(socket(dir.path(), &binding)).unwrap();
    let mut cfg = configured(&[&binding.id]);
    cfg.policies[0].plugin = Some(binding.clone());
    host.activate(52, Some(&cfg), || ());
    (dir, host, binding, listener)
}

fn context() -> Context<'static> {
    context_at(52)
}

fn context_at(revision: u64) -> Context<'static> {
    static METHOD: Method = Method::GET;
    Context {
        request_id: uuid::Uuid::new_v4(),
        revision,
        policy: "quota",
        route: "test",
        method: &METHOD,
        consumer_policy: Some("auth"),
        consumer: Some("team"),
    }
}

fn configured(ids: &[&str]) -> Config {
    let mut config = Config::default();
    for (i, id) in ids.iter().enumerate() {
        config.policies.push(Policy {
            id: format!("private-policy-{i}"),
            plugin: Some(PluginBinding {
                id: (*id).into(),
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    config
}

fn activate(host: &Host, revision: u64, ids: &[&str]) {
    host.activate(revision, Some(&configured(ids)), || ());
}

fn observed(host: &Host) -> Value {
    serde_json::to_value(host.observations(|| panic!("enabled host must read its own revision")))
        .unwrap()
}

fn row<'a>(view: &'a Value, id: &str) -> &'a Value {
    view["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap()
}

fn assert_timestamp(value: &Value) {
    let time = value.as_str().unwrap();
    assert_eq!(time.len(), 24);
    assert!(time.ends_with('Z'));
    assert!(chrono::DateTime::parse_from_rfc3339(time).is_ok());
}

async fn receive(listener: &UnixListener) -> (UnixStream, Request) {
    timeout(Duration::from_secs(2), async {
        let (mut io, _) = listener.accept().await.unwrap();
        let request = wire::read_frame(&mut io).await.unwrap();
        (io, request)
    })
    .await
    .unwrap()
}

async fn reply(listener: &UnixListener, action: Action) -> Request {
    let (mut io, request) = receive(listener).await;
    wire::write_frame(&mut io, &request.reply(action))
        .await
        .unwrap();
    request
}

#[test]
fn bindings_and_private_directory_are_checked_without_contacting_plugins() {
    let disabled = Host(None);
    let mut cfg = Config::default();
    assert!(disabled.metrics().is_none());
    assert!(disabled.validate(&cfg).is_ok());
    let mut binding = PluginBinding::default();
    for id in [
        "",
        ".",
        "../x",
        "/tmp/name",
        "name.sock",
        "a b",
        &"a".repeat(33),
    ] {
        binding.id = id.into();
        assert!(validate(&binding).is_err());
    }
    binding.id = "A0_-".repeat(8);
    binding.timeout_ms = 5_001;
    assert!(validate(&binding).is_err());
    binding.timeout_ms = 5_000;
    binding.credential = "x-api-key".into();
    assert!(validate(&binding).is_err());
    binding.credential = "none".into();
    assert!(validate(&binding).is_ok());
    cfg.policies.push(Policy {
        plugin: Some(binding),
        ..Default::default()
    });
    assert!(disabled.validate(&cfg).is_err());
    let dir = private_dir();
    assert!(Host::open(Path::new("relative").into()).is_err());
    let alias = dir.path().join("alias");
    symlink(dir.path(), &alias).unwrap();
    assert!(Host::open(alias.join("")).is_err());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Host::open(dir.path().into()).is_err());
}

#[tokio::test]
async fn observations_merge_configured_ids_without_probing_or_creating_samples() {
    let disabled = Host(None);
    let revision = disabled.activate(8, None, || 8);
    assert_eq!(
        serde_json::to_value(disabled.observations(|| revision)).unwrap(),
        json!({"enabled":false, "revision":8, "capacity":512, "evictions":0, "rows":[]})
    );
    let (_dir, host, binding, listener) = fixture();
    let original = host.metrics();
    activate(&host, 53, &[&binding.id, "Auth", "Auth", "auth"]);
    let view = observed(&host);
    assert_eq!(view["enabled"], true);
    assert_eq!(view["revision"], 53);
    assert_eq!(view["rows"].as_array().unwrap().len(), 3);
    assert_eq!(view["rows"][0]["id"], "Auth");
    assert_eq!(view["rows"][1]["id"], "auth");
    assert_eq!(
        view["rows"][2],
        json!({
            "id":"test-v1","configured":true,"sampled":false,"inFlight":0,
            "allowed":0,"denied":0,"unavailable":0,"busy":0,"reportPending":0,
            "reportAcknowledged":0,"reportFailed":0,"reportRetries":0,
            "lastAuthorization":null,"lastAuthorizationAt":null,
            "lastReport":null,"lastReportAt":null
        })
    );
    assert!(!view.to_string().contains("private-policy"));
    activate(&host, 54, &[]);
    assert_eq!(observed(&host)["rows"], json!([]));
    assert_eq!(host.metrics(), original);
    assert!(
        timeout(Duration::from_millis(10), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn preview_checks_path_bounds_without_a_live_plugin() {
    let dir = private_dir();
    let mut cfg = Config::default();
    let binding = PluginBinding {
        id: "auth".into(),
        ..Default::default()
    };
    cfg.policies.push(Policy {
        plugin: Some(binding),
        ..Default::default()
    });
    let host = Host::open(dir.path().into()).unwrap();
    host.validate(&cfg).unwrap();
    let long = dir.path().join("socket-path-".repeat(12));
    fs::create_dir(&long).unwrap();
    fs::set_permissions(&long, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(Host::open(long).unwrap().validate(&cfg).is_err());
}

#[tokio::test]
async fn frames_are_bounded_and_errors_do_not_echo_input() {
    for len in [0, wire::MAX_FRAME as u32 + 1, u32::MAX] {
        let error = wire::read_frame::<wire::Reply>(&mut len.to_be_bytes().as_slice())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }
    let mut frame = Vec::new();
    assert!(
        wire::write_frame(&mut frame, &"x".repeat(wire::MAX_FRAME))
            .await
            .is_err()
    );
    assert!(frame.is_empty());
    wire::write_frame(&mut frame, &"x".repeat(wire::MAX_FRAME - 2))
        .await
        .unwrap();
    assert_eq!(frame.len(), wire::MAX_FRAME + 4);
    assert_eq!(
        wire::read_frame::<String>(&mut frame.as_slice())
            .await
            .unwrap()
            .len(),
        wire::MAX_FRAME - 2
    );
    frame.clear();
    let data = serde_json::json!({
        "version": 1, "requestId": uuid::Uuid::new_v4(), "action":"allow", "private-test-field": true
    });
    wire::write_frame(&mut frame, &data).await.unwrap();
    let error = wire::read_frame::<wire::Reply>(&mut frame.as_slice())
        .await
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(!error.to_string().contains("private-test-field"));
    assert!(
        wire::read_frame::<wire::Reply>(&mut &frame[..6])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_accepted_stream_keeps_metadata_only_and_retries_its_original_target() {
    let (dir, host, mut binding, listener) = fixture();
    binding.credential = "bearer".into();
    let ctx = context();
    let id = ctx.request_id;
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, "Bearer demo-only".parse().unwrap());
    headers.insert("cookie", "private-cookie".parse().unwrap());
    let (authorized, request) = tokio::join!(
        host.authorize(&binding, ctx, &mut headers),
        reply(&listener, Action::Allow),
    );
    let receipt = authorized.unwrap().unwrap();
    assert!(!headers.contains_key(AUTHORIZATION));
    let data = serde_json::to_value(&request).unwrap();
    assert_eq!(
        data,
        serde_json::json!({
            "kind":"authorize","version":1,"requestId":id,"revision":52,
            "policy":"quota","route":"test","method":"GET","consumerPolicy":"auth",
            "consumer":"team","bearer":"demo-only","report":true
        })
    );
    assert_eq!(host.metrics().unwrap()["inFlight"], 0);
    assert_eq!(host.metrics().unwrap()["reportPending"], 1);
    binding.id = "test-v2".into();
    binding.credential.clear();
    binding.report = false;
    let replacement = UnixListener::bind(socket(dir.path(), &binding)).unwrap();
    activate(&host, 53, &[&binding.id]);
    let (next, _) = tokio::join!(
        host.authorize(&binding, context_at(53), &mut headers),
        reply(&replacement, Action::Allow),
    );
    assert!(next.unwrap().is_none());
    assert_eq!(host.metrics().unwrap()["reportPending"], 1);
    let view = observed(&host);
    let old = row(&view, "test-v1");
    assert_eq!(old["configured"], false);
    assert_eq!(old["sampled"], true);
    assert_eq!(old["inFlight"], 0);
    assert_eq!(old["reportPending"], 1);
    assert_eq!(old["lastAuthorization"], "allowed");
    assert_timestamp(&old["lastAuthorizationAt"]);
    assert!(old["lastReport"].is_null());
    let new = row(&view, "test-v2");
    assert_eq!(new["configured"], true);
    assert_eq!(new["allowed"], 1);
    assert_eq!(new["reportPending"], 0);
    assert!(!view.to_string().contains("demo-only"));
    receipt.finish(200, 11, 45, Some((0, 7)));
    let (mut first_io, first) = receive(&listener).await;
    // A stale acknowledgement must not settle the event.
    let mut invalid = first.reply(Action::Ack);
    invalid.request_id = uuid::Uuid::new_v4();
    wire::write_frame(&mut first_io, &invalid).await.unwrap();
    let retry = reply(&listener, Action::Ack).await;
    let data = serde_json::to_value(&retry).unwrap();
    assert_eq!(serde_json::to_value(&first).unwrap(), data);
    assert_eq!(
        data,
        serde_json::json!({
            "kind":"finish","version":1,"requestId":id,"revision":52,
            "policy":"quota","route":"test","consumerPolicy":"auth","consumer":"team",
            "status":200,"bytesIn":11,"bytesOut":45,"usage":{"inputTokens":0,"outputTokens":7}
        })
    );
    host.drain().await;
    let metrics = host.metrics().unwrap();
    assert_eq!(metrics["reportRetries"], 1);
    assert_eq!(metrics["reportPending"], 0);
    assert_eq!(metrics["reportAcknowledged"], 1);
    assert_eq!(metrics["reportFailed"], 0);
    activate(&host, 54, &["test-v1"]);
    let view = observed(&host);
    let old = row(&view, "test-v1");
    assert_eq!(old["configured"], true);
    assert_eq!(old["reportPending"], 0);
    assert_eq!(old["reportRetries"], 1);
    assert_eq!(old["reportAcknowledged"], 1);
    assert_eq!(old["lastReport"], "acknowledged");
    assert_timestamp(&old["lastReportAt"]);
    assert!(row(&view, "test-v2")["lastReport"].is_null());
}

#[tokio::test]
async fn failures_and_declines_do_not_trigger_completion_or_transfer_credentials() {
    let (_dir, host, mut binding, listener) = fixture();
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, "Bearer client-only".parse().unwrap());
    for (action, expected) in [
        (Action::Unauthorized, 401),
        (Action::Forbidden, 403),
        (Action::Limited, 429),
        (Action::Ack, 503),
    ] {
        let (result, request) = tokio::join!(
            host.authorize(&binding, context(), &mut headers),
            reply(&listener, action),
        );
        assert_eq!(result.err().unwrap().as_u16(), expected);
        let view = observed(&host);
        assert_eq!(
            row(&view, &binding.id)["lastAuthorization"],
            if expected == 503 {
                "unavailable"
            } else {
                "denied"
            }
        );
        let Request::Authorize(auth) = request else {
            panic!()
        };
        assert!(auth.bearer.is_none());
    }
    assert!(headers.contains_key(AUTHORIZATION));
    for change_version in [true, false] {
        let (result, ()) = tokio::join!(host.authorize(&binding, context(), &mut headers), async {
            let (mut io, req) = receive(&listener).await;
            let mut reply = req.reply(Action::Allow);
            if change_version {
                reply.version += 1;
            } else {
                reply.request_id = uuid::Uuid::new_v4();
            }
            wire::write_frame(&mut io, &reply).await.unwrap();
        },);
        assert_eq!(result.err(), Some(StatusCode::SERVICE_UNAVAILABLE));
    }
    binding.credential = "bearer".into();
    let too_long = format!("Bearer {}", "x".repeat(2049));
    for values in [
        vec![],
        vec!["Bearer "],
        vec!["Basic test"],
        vec!["Bearer x y"],
        vec!["Bearer a", "Bearer b"],
        vec![too_long.as_str()],
    ] {
        headers.clear();
        for value in values {
            headers.append(AUTHORIZATION, value.parse().unwrap());
        }
        let error = host
            .authorize(&binding, context(), &mut headers)
            .await
            .err();
        assert_eq!(error, Some(StatusCode::UNAUTHORIZED));
    }
    let metrics = host.metrics().unwrap();
    assert_eq!(metrics["denied"], 9);
    assert_eq!(metrics["unavailable"], 3);
    assert_eq!(metrics["reportPending"], 0);
    let view = observed(&host);
    let current = row(&view, &binding.id);
    assert_eq!(current["denied"], 9);
    assert_eq!(current["unavailable"], 3);
    assert_eq!(current["lastAuthorization"], "rejected");
    assert_eq!(current["reportPending"], 0);
    assert!(current["lastReport"].is_null());
}

#[tokio::test]
async fn busy_gates_reject_before_opening_a_socket() {
    let (_dir, host, binding, _listener) = fixture();
    let active = host.0.as_ref().unwrap();
    let mut headers = HeaderMap::new();
    let permits = active.auth.try_acquire_many(AUTHORIZATIONS as u32).unwrap();
    assert!(
        host.authorize(&binding, context(), &mut headers)
            .await
            .is_err()
    );
    drop(permits);
    let slots: Vec<_> = (0..REPORTS)
        .map(|_| active.reports.reserve().unwrap())
        .collect();
    assert!(
        host.authorize(&binding, context(), &mut headers)
            .await
            .is_err()
    );
    assert_eq!(host.metrics().unwrap()["busy"], 2);
    assert_eq!(host.metrics().unwrap()["reportPending"], REPORTS);
    let view = observed(&host);
    let current = row(&view, &binding.id);
    assert_eq!(current["busy"], 2);
    assert_eq!(current["lastAuthorization"], "busy");
    assert_eq!(current["inFlight"], 0);
    assert_eq!(current["reportPending"], 0);
    drop(slots);
    assert_eq!(host.metrics().unwrap()["reportPending"], 0);
}

#[tokio::test]
async fn approval_releases_authorization_permit_and_cancellation_reports_unknown_usage() {
    let (_dir, host, binding, listener) = fixture();
    let mut headers = HeaderMap::new();
    let mut pending = Box::pin(host.authorize(&binding, context(), &mut headers));
    let (_io, _) = tokio::select! {
        _ = &mut pending => panic!("plugin has not replied"),
        accepted = receive(&listener) => accepted,
    };
    assert_eq!(host.metrics().unwrap()["reportPending"], 1);
    let view = observed(&host);
    let current = row(&view, &binding.id);
    assert_eq!(current["inFlight"], 1);
    assert_eq!(current["reportPending"], 1);
    drop(pending);
    assert_eq!(host.metrics().unwrap()["reportPending"], 0);
    assert_eq!(host.metrics().unwrap()["inFlight"], 0);
    let view = observed(&host);
    let current = row(&view, &binding.id);
    assert_eq!(current["inFlight"], 0);
    assert_eq!(current["reportPending"], 0);
    assert!(current["lastAuthorization"].is_null());
    assert!(current["lastReport"].is_null());
    let (authorized, request) = tokio::join!(
        host.authorize(&binding, context(), &mut headers),
        reply(&listener, Action::Allow),
    );
    drop(authorized.unwrap().unwrap());
    let ((), event) = tokio::join!(host.drain(), reply(&listener, Action::Ack));
    assert_eq!(request.request_id(), event.request_id());
    let Request::Finish(event) = event else {
        panic!()
    };
    assert_eq!(event.status, 499);
    assert!(event.usage.is_none());
    assert_eq!(host.metrics().unwrap()["reportAcknowledged"], 1);
}

#[tokio::test]
async fn timeout_and_exhausted_retries_release_all_slots() {
    let (_dir, host, mut binding, listener) = fixture();
    binding.timeout_ms = 50;
    let mut headers = HeaderMap::new();
    let (expired, (_socket, _)) = tokio::join!(
        host.authorize(&binding, context(), &mut headers),
        receive(&listener),
    );
    assert_eq!(expired.err(), Some(StatusCode::SERVICE_UNAVAILABLE));
    assert_eq!(host.metrics().unwrap()["reportPending"], 0);
    assert_eq!(
        observed(&host)["rows"][0]["lastAuthorization"],
        "unavailable"
    );
    binding.timeout_ms = 0;
    let (approved, _) = tokio::join!(
        host.authorize(&binding, context(), &mut headers),
        reply(&listener, Action::Allow),
    );
    drop(listener);
    approved.unwrap().unwrap().finish(502, 1, 2, None);
    host.drain().await;
    let metrics = host.metrics().unwrap();
    assert_eq!(metrics["reportPending"], 0);
    assert_eq!(metrics["reportFailed"], 1);
    assert_eq!(metrics["reportRetries"], 2);
    let view = observed(&host);
    let current = row(&view, &binding.id);
    assert_eq!(current["lastAuthorization"], "allowed");
    assert_eq!(current["lastReport"], "failed");
    assert_timestamp(&current["lastReportAt"]);
    assert_eq!(current["reportFailed"], 1);
    assert_eq!(current["reportRetries"], 2);
    assert_eq!(current["reportPending"], 0);
}

#[tokio::test]
async fn refused_and_missing_sockets_are_offline_observations() {
    let (dir, host, binding, listener) = fixture();
    drop(listener);
    for attempt in 1..=2 {
        if attempt == 2 {
            fs::remove_file(socket(dir.path(), &binding)).unwrap();
        }
        let result = host
            .authorize(&binding, context(), &mut HeaderMap::new())
            .await;
        assert_eq!(result.err(), Some(StatusCode::SERVICE_UNAVAILABLE));
        let view = observed(&host);
        let current = row(&view, &binding.id);
        assert_eq!(current["configured"], true);
        assert_eq!(current["lastAuthorization"], "offline");
        assert_eq!(current["unavailable"], attempt);
        assert_eq!(current["reportPending"], 0);
        assert!(current["lastReport"].is_null());
    }
    host.activate(53, None, || ());
    let view = observed(&host);
    assert_eq!(view["revision"], 53);
    assert_eq!(row(&view, &binding.id)["configured"], false);
}

#[tokio::test]
async fn a_full_history_keeps_every_permit_holder_and_does_not_limit_new_calls() {
    let (_dir, host, binding, listener) = fixture();
    let active = host.0.as_ref().unwrap();
    let samples = &active.observations;
    let capacity = 512;
    let names: Vec<_> = (0..REPORTS)
        .map(|i| format!("report-{i}"))
        .chain((0..AUTHORIZATIONS).map(|i| format!("auth-{i}")))
        .chain((0..2 * capacity).map(|i| format!("busy-{i}")))
        .collect();
    activate(
        &host,
        53,
        &names.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let reports: Vec<_> = (0..REPORTS)
        .map(|i| {
            let guard = samples
                .begin(&format!("report-{i}"), 53, active.auth.try_acquire().ok())
                .unwrap();
            let slot = guard.reserve(active.reports.reserve().unwrap());
            guard.complete(None);
            slot
        })
        .collect();
    let authorizations: Vec<_> = (0..AUTHORIZATIONS)
        .map(|i| {
            samples
                .begin(&format!("auth-{i}"), 53, active.auth.try_acquire().ok())
                .unwrap()
        })
        .collect();

    // Rotate more than a full table of unrelated IDs while every business
    // permit is held. Snapshots and configuration must not pin idle entries.
    for i in 0..2 * capacity {
        assert!(matches!(
            samples.begin(&format!("busy-{i}"), 53, None),
            Err(Failure::Busy)
        ));
    }
    activate(&host, 54, &["busy-0", "busy-0", "auth-0", "unseen"]);
    assert!(matches!(
        samples.begin("busy-1", 53, None),
        Err(Failure::Unavailable)
    ));
    let view = observed(&host);
    assert_eq!(view["capacity"], capacity);
    assert_eq!(view["evictions"], capacity + AUTHORIZATIONS + REPORTS);
    assert_eq!(view["rows"].as_array().unwrap().len(), capacity + 2);
    assert_eq!(row(&view, "busy-0")["sampled"], false);
    assert_eq!(row(&view, "busy-0")["busy"], 0);
    assert_eq!(row(&view, "auth-0")["configured"], true);
    for i in 0..REPORTS {
        assert_eq!(row(&view, &format!("report-{i}"))["reportPending"], 1);
    }
    for i in 0..AUTHORIZATIONS {
        assert_eq!(row(&view, &format!("auth-{i}"))["inFlight"], 1);
    }
    drop(authorizations);
    drop(reports);

    activate(&host, 55, &[&binding.id]);
    let mut headers = HeaderMap::new();
    let (authorized, _) = tokio::join!(
        host.authorize(&binding, context_at(55), &mut headers),
        reply(&listener, Action::Allow)
    );
    drop(authorized.unwrap().unwrap());
    let ((), _) = tokio::join!(host.drain(), reply(&listener, Action::Ack));
    activate(&host, 56, &[]);
    let view = observed(&host);
    let current = row(&view, &binding.id);
    assert_eq!(current["allowed"], 1);
    assert_eq!(current["reportAcknowledged"], 1);
    assert_eq!(current["reportPending"], 0);
    assert_eq!(view["rows"].as_array().unwrap().len(), capacity);
    assert_eq!(host.metrics().unwrap()["reportPending"], 0);
    assert_eq!(host.metrics().unwrap()["inFlight"], 0);
}

#[tokio::test]
async fn a_different_socket_owner_does_not_receive_authentication_metadata() {
    let (_dir, mut host, mut binding, listener) = fixture();
    let active = host.0.as_mut().unwrap();
    active.uid = active.uid.wrapping_add(1);
    binding.credential = "bearer".into();
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, "Bearer only-for-plugin".parse().unwrap());
    let (result, peer) = tokio::join!(
        host.authorize(&binding, context(), &mut headers),
        timeout(Duration::from_secs(1), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.read(&mut [0]).await.unwrap()
        })
    );
    assert_eq!(peer.unwrap(), 0);
    assert_eq!(result.err(), Some(StatusCode::SERVICE_UNAVAILABLE));
}
