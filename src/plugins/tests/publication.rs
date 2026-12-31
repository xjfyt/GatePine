use super::*;
use crate::{
    history::History,
    runtime::{Candidate, Runtime},
    workers::Workers,
};

fn no_calls(listener: UnixListener) {
    let listener = listener.into_std().unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn late_authorizations_cannot_cross_removal_or_reactivation() {
    let (dir, host, mut binding, listener) = fixture();
    binding.credential = "bearer".into();
    let replacement = UnixListener::bind(dir.path().join("test-v2.sock")).unwrap();
    let before_switch = context();
    let before_rollback = context();
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, "Bearer demo-only".parse().unwrap());
    activate(&host, 53, &["test-v2"]);

    // A busy host must not recreate an unobserved retired ID.
    let active = host.0.as_ref().unwrap();
    let permits = active.auth.try_acquire_many(AUTHORIZATIONS as u32).unwrap();
    let result = host.authorize(&binding, before_switch, &mut headers).await;
    assert_eq!(result.err(), Some(StatusCode::SERVICE_UNAVAILABLE));
    drop(permits);
    let result = host.authorize(&binding, context(), &mut headers).await;
    assert_eq!(result.err(), Some(StatusCode::SERVICE_UNAVAILABLE));
    let view = observed(&host);
    assert_eq!(view["rows"].as_array().unwrap().len(), 1);
    assert_eq!(row(&view, "test-v2")["sampled"], false);

    activate(&host, 54, &[&binding.id]);
    for ctx in [before_rollback, context_at(55)] {
        let result = host.authorize(&binding, ctx, &mut headers).await;
        assert_eq!(result.err(), Some(StatusCode::SERVICE_UNAVAILABLE));
    }
    let view = observed(&host);
    assert_eq!(view["revision"], 54);
    assert_eq!(row(&view, &binding.id)["sampled"], false);
    let metrics = host.metrics().unwrap();
    assert_eq!(metrics["unavailable"], 4);
    assert_eq!(metrics["busy"], 0);
    assert_eq!(metrics["inFlight"], 0);
    assert_eq!(metrics["reportPending"], 0);
    assert!(headers.contains_key(AUTHORIZATION));
    no_calls(replacement);

    let (result, request) = tokio::join!(
        host.authorize(&binding, context_at(54), &mut headers),
        reply(&listener, Action::Forbidden),
    );
    assert_eq!(result.err(), Some(StatusCode::FORBIDDEN));
    assert!(matches!(request, Request::Authorize(auth) if auth.revision == 54));
    assert!(!headers.contains_key(AUTHORIZATION));
    no_calls(listener);
}

#[tokio::test]
async fn continuous_id_accepts_old_snapshot_and_registered_work_survives_removal() {
    let (_dir, host, binding, listener) = fixture();
    let ctx = context();
    let id = ctx.request_id;
    // The ID still exists on a policy with no route. The original binding
    // requested a report, even though the replacement policy does not.
    activate(&host, 53, &["other", &binding.id]);
    let mut headers = HeaderMap::new();
    let mut pending = Box::pin(host.authorize(&binding, ctx, &mut headers));
    let (mut io, request) = tokio::select! {
        _ = &mut pending => panic!("authorization should wait for the plugin"),
        incoming = receive(&listener) => incoming,
    };
    assert!(matches!(&request, Request::Authorize(auth) if auth.revision == 52 && auth.report));
    activate(&host, 54, &["other"]);
    let late = host
        .authorize(&binding, context_at(53), &mut HeaderMap::new())
        .await;
    assert_eq!(late.err(), Some(StatusCode::SERVICE_UNAVAILABLE));
    let view = observed(&host);
    let old = row(&view, &binding.id);
    assert_eq!(old["configured"], false);
    assert_eq!(old["inFlight"], 1);
    assert_eq!(old["reportPending"], 1);
    assert_eq!(old["unavailable"], 1);
    assert_eq!(old["lastAuthorization"], "unavailable");

    wire::write_frame(&mut io, &request.reply(Action::Allow))
        .await
        .unwrap();
    let receipt = pending.await.unwrap().unwrap();
    let view = observed(&host);
    let old = row(&view, &binding.id);
    assert_eq!(old["inFlight"], 0);
    assert_eq!(old["reportPending"], 1);
    assert_eq!(old["allowed"], 1);
    drop(receipt);
    let ((), event) = tokio::join!(host.drain(), reply(&listener, Action::Ack));
    assert_eq!(event.request_id(), id);
    assert!(matches!(event, Request::Finish(done) if done.revision == 52 && done.status == 499));
    let view = observed(&host);
    let old = row(&view, &binding.id);
    assert_eq!(old["reportPending"], 0);
    assert_eq!(old["reportAcknowledged"], 1);
    assert_eq!(row(&view, "other")["sampled"], false);
    no_calls(listener);
}

#[tokio::test]
async fn runtime_only_activates_committed_and_ready_bindings() -> anyhow::Result<()> {
    for initial in ["test-v1", "invalid.id"] {
        let data = private_dir();
        let history = Arc::new(History::open(Path::new(":memory:"))?);
        history.commit_operation(0, &configured(&[initial]), "test", "startup", None)?;
        let (_guard, workers) = Workers::start(1)?;
        let mut rt = Runtime::new(data.path(), history, 16, workers, 9080)?;
        Arc::get_mut(&mut rt).unwrap().plugins = Host::open(data.path().into())?;
        rt.restore().await?;
        let startup = observed(&rt.plugins);
        assert_eq!(startup["revision"], 1);
        if initial == "invalid.id" {
            assert!(!rt.snapshot().ready);
            assert_eq!(startup["rows"], json!([]));
        } else {
            assert!(rt.snapshot().ready);
            assert_eq!(row(&startup, initial)["configured"], true);
        }

        let candidate = || Candidate::New(Box::new(configured(&["test-v2"])));
        rt.preview(1, configured(&["test-v2"])).await?;
        assert_eq!(observed(&rt.plugins), startup);
        // Empty audit actor fails the SQLite commit after successful prepare.
        assert!(
            rt.publish(1, candidate(), String::new(), "fail".into(), None)
                .await
                .is_err()
        );
        assert_eq!(observed(&rt.plugins), startup);
        assert_eq!(rt.snapshot().revision, 1);
        rt.publish(1, candidate(), "test".into(), "switch".into(), None)
            .await?;
        assert!(rt.snapshot().ready);
        let switched = observed(&rt.plugins);
        assert_eq!(switched["revision"], 2);
        assert_eq!(switched["rows"].as_array().unwrap().len(), 1);
        assert_eq!(row(&switched, "test-v2")["configured"], true);

        let result = rt
            .publish(
                2,
                Candidate::Restore(1),
                "test".into(),
                "restore".into(),
                None,
            )
            .await;
        if initial == "invalid.id" {
            assert!(result.is_err());
            assert_eq!(observed(&rt.plugins), switched);
        } else {
            result?;
            let restored = observed(&rt.plugins);
            assert_eq!(restored["revision"], 3);
            assert_eq!(row(&restored, initial)["configured"], true);
            let host = rt.plugins.0.as_ref().unwrap();
            assert!(matches!(
                host.observations
                    .begin(initial, 1, host.auth.try_acquire().ok()),
                Err(Failure::Unavailable)
            ));
            assert!(
                host.observations
                    .begin(initial, 3, host.auth.try_acquire().ok())
                    .is_ok()
            );
        }
        rt.shutdown(0).await;
    }
    Ok(())
}
