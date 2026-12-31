use super::*;
use crate::model::Policy;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};
use tempfile::TempDir;
use tokio::{
    io::AsyncReadExt,
    net::{UnixListener, UnixStream},
};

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
    (dir, host, binding, listener)
}

fn context() -> Context<'static> {
    static METHOD: Method = Method::GET;
    Context {
        request_id: uuid::Uuid::new_v4(),
        revision: 52,
        policy: "quota",
        route: "test",
        method: &METHOD,
        consumer_policy: Some("auth"),
        consumer: Some("team"),
    }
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
    let (next, _) = tokio::join!(
        host.authorize(&binding, context(), &mut headers),
        reply(&replacement, Action::Allow),
    );
    assert!(next.unwrap().is_none());
    assert_eq!(host.metrics().unwrap()["reportPending"], 1);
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
    drop(pending);
    assert_eq!(host.metrics().unwrap()["reportPending"], 0);
    assert_eq!(host.metrics().unwrap()["inFlight"], 0);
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
