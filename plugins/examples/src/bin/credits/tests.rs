use super::*;
use gatepine_plugin_sdk::Usage;
use std::{os::unix::fs::PermissionsExt, path::PathBuf};
use tempfile::TempDir;
use uuid::Uuid;

fn path() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let file = dir.path().canonicalize().unwrap().join("credits.sqlite");
    (dir, file)
}

fn fixture() -> (TempDir, PathBuf) {
    let pair = path();
    initialize(&pair.1, "keys", "team", 1, 3600).unwrap();
    pair
}

fn request(id: Uuid) -> Authorize {
    Authorize {
        version: 1,
        request_id: id,
        revision: u64::MAX,
        route: "demo".into(),
        method: "POST".into(),
        policy: "points".into(),
        report: true,
        consumer_policy: Some("keys".into()),
        consumer: Some("team".into()),
        bearer: None,
    }
}

fn event(id: Uuid, status: u16) -> Finish {
    Finish {
        version: 1,
        request_id: id,
        revision: u64::MAX,
        route: "demo".into(),
        policy: "points".into(),
        status,
        consumer_policy: Some("keys".into()),
        consumer: Some("team".into()),
        bytes_in: 0,
        bytes_out: u64::MAX,
        usage: None,
    }
}

fn rows(file: &Path, state: &str) -> i64 {
    connect(file, Access::Serve)
        .unwrap()
        .query_row("SELECT count(*) FROM calls WHERE state=?1", [state], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn explicit_initialization_never_replenishes_or_repurposes_a_file() {
    let (_dir, file) = path();
    assert!(Credits::open(&file).is_err());
    for (quota, ttl) in [(0, 30), (LIMIT + 1, 30), (2, 0), (1, 86401)] {
        assert!(initialize(&file, "keys", "team", quota, ttl).is_err());
    }
    assert!(!file.exists());
    initialize(&file, "keys", "team", 2, 30).unwrap();
    assert!(initialize(&file, "keys", "team", 50, 30).is_err());
    let db = connect(&file, Access::Serve).unwrap();
    let page: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap();
    let pages: i64 = db
        .query_row("PRAGMA max_page_count", [], |r| r.get(0))
        .unwrap();
    assert_eq!(page * pages, BYTES);
    db.execute("UPDATE account SET rule='other'", []).unwrap();
    assert!(Credits::open(&file).is_err());
    let (_dir, foreign) = path();
    fs::write(&foreign, b"unrelated file").unwrap();
    assert!(Credits::open(&foreign).is_err());
    assert_eq!(fs::read(&foreign).unwrap(), b"unrelated file");
}

#[tokio::test]
async fn unbound_identity_or_disabled_reports_cannot_reserve() {
    let (_dir, file) = fixture();
    let p = Credits::open(&file).unwrap();
    let mut q = request(Uuid::new_v4());
    q.report = false;
    assert!(p.authorize(&q).await.is_err());
    q.report = true;
    q.bearer = Some("do-not-record".into());
    assert!(p.authorize(&q).await.is_err());
    q.bearer = None;
    q.consumer_policy = Some("elsewhere".into());
    assert_eq!(p.authorize(&q).await.unwrap(), Decision::Forbidden);
    q.consumer_policy = Some("keys".into());
    q.consumer = None;
    assert_eq!(p.authorize(&q).await.unwrap(), Decision::Forbidden);
    assert_eq!(rows(&file, "held"), 0);
    assert!(p.finish(event(q.request_id, 200)).await.is_err());
}

#[tokio::test]
async fn two_connections_contend_for_one_unit_with_idempotent_decisions() {
    let (_dir, file) = fixture();
    let a = Credits::open(&file).unwrap();
    let b = Credits::open(&file).unwrap();
    let mut calls = tokio::task::JoinSet::new();
    for n in 0..24 {
        let p = if n % 2 == 0 { a.clone() } else { b.clone() };
        calls.spawn(async move {
            let q = request(Uuid::new_v4());
            (q.request_id, p.authorize(&q).await.unwrap())
        });
    }
    let mut held = Vec::new();
    let mut rejected = Vec::new();
    while let Some(v) = calls.join_next().await {
        match v.unwrap() {
            (id, Decision::Allow) => held.push(id),
            (id, Decision::Limited) => rejected.push(id),
            _ => panic!("unexpected decision"),
        }
    }
    assert_eq!((held.len(), rejected.len()), (1, 23));
    let id = held[0];
    assert_eq!(b.authorize(&request(id)).await.unwrap(), Decision::Allow);
    let mut different = request(id);
    different.method = "GET".into();
    assert_eq!(a.authorize(&different).await.unwrap(), Decision::Forbidden);
    a.finish(event(id, 499)).await.unwrap();
    assert_eq!(
        a.authorize(&request(rejected[0])).await.unwrap(),
        Decision::Limited
    );
    assert!(a.finish(event(rejected[0], 200)).await.is_err());
    assert!(a.finish(event(id, 200)).await.is_err());
    assert_eq!(
        a.authorize(&request(Uuid::new_v4())).await.unwrap(),
        Decision::Allow
    );
    assert_eq!(rows(&file, "held"), 1);
    assert_eq!(rows(&file, "released"), 1);
    assert_eq!(rows(&file, "spent"), 0);
}

#[tokio::test]
async fn completion_survives_restart_and_conflicts_never_replace_it() {
    let (_dir, file) = fixture();
    let id = Uuid::new_v4();
    let grant = Credits::open(&file).unwrap();
    assert_eq!(
        grant.authorize(&request(id)).await.unwrap(),
        Decision::Allow
    );
    drop(grant);
    let p = Credits::open(&file).unwrap();
    for i in 0..4 {
        let mut report = event(id, 204);
        match i {
            0 => report.revision = 1,
            1 => report.consumer = None,
            2 => report.route = "other".into(),
            _ => report.policy = "wrong".into(),
        }
        assert!(p.finish(report).await.is_err());
    }
    assert_eq!(rows(&file, "held"), 1);
    p.finish(event(id, 204)).await.unwrap();
    drop(p);
    let p = Credits::open(&file).unwrap();
    p.finish(event(id, 204)).await.unwrap();
    let mut conflict = event(id, 204);
    conflict.usage = Some(Usage {
        input_tokens: 0,
        output_tokens: 0,
    });
    assert!(p.finish(conflict).await.is_err());
    assert!(p.finish(event(id, 200)).await.is_err());
    assert_eq!(
        p.authorize(&request(id)).await.unwrap(),
        Decision::Forbidden
    );
    assert_eq!(
        p.authorize(&request(Uuid::new_v4())).await.unwrap(),
        Decision::Limited
    );
    assert_eq!(rows(&file, "spent"), 1);
}

#[tokio::test]
async fn exact_expiry_and_backwards_clock_release_without_late_charge() {
    for rollback in [false, true] {
        let (_dir, file) = fixture();
        let p = Credits::open(&file).unwrap();
        let id = Uuid::new_v4();
        assert_eq!(p.authorize(&request(id)).await.unwrap(), Decision::Allow);
        let mut db = p.0.lock().await;
        let (start, end): (i64, i64) = db
            .query_row("SELECT started_ms,deadline_ms FROM calls", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        transaction(&mut db, Operation::Sweep, || Ok(end - 1)).unwrap();
        assert_eq!(rows(&file, "held"), 1);
        let at = if rollback { start } else { end };
        transaction(&mut db, Operation::Finish(event(id, 200)), || Ok(at)).unwrap();
        transaction(&mut db, Operation::Finish(event(id, 200)), || Ok(end + 1)).unwrap();
        drop(db);
        assert_eq!(rows(&file, "expired"), 1);
        assert_eq!(rows(&file, "spent"), 0);
        assert!(p.authorize(&request(Uuid::new_v4())).await.is_err());
        assert!(p.finish(event(id, 499)).await.is_err());
    }
}

#[tokio::test]
async fn full_ledger_keeps_existing_holds_and_rejects_new_ids() {
    let (_dir, file) = fixture();
    let p = Credits::open(&file).unwrap();
    let id = Uuid::new_v4();
    assert_eq!(p.authorize(&request(id)).await.unwrap(), Decision::Allow);
    p.0.lock()
        .await
        .execute(
            "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n+1<?1)
         INSERT INTO calls(request_id,revision,policy,route,method,started_ms,deadline_ms,state)
         SELECT printf('00000000-0000-4000-8000-%012d',n),'1','points','api','GET',1,3600001,'expired' FROM ids",
            [LIMIT],
        )
        .unwrap();
    assert_eq!(rows(&file, "expired"), LIMIT - 1);
    let report = inspect::read(&file, None, now_ms).unwrap();
    assert_eq!(report["records"], LIMIT);
    assert_eq!(report["recordLimit"], LIMIT);
    assert_eq!(report["expiredWithoutReport"], LIMIT - 1);
    assert!(p.authorize(&request(Uuid::new_v4())).await.is_err());
    p.finish(event(id, 503)).await.unwrap();
    assert_eq!(rows(&file, "released"), 1);
    assert!(p.authorize(&request(Uuid::new_v4())).await.is_err());
    p.0.lock().await.execute(
        "INSERT INTO calls VALUES('overflow','1','points','api','GET',1,3600001,'expired',NULL,NULL,NULL)",
        [],
    ).unwrap();
    assert!(inspect::read(&file, None, now_ms).is_err());
}

#[tokio::test]
async fn busy_writer_fails_closed_and_does_not_leak_a_hold() {
    let (_dir, file) = fixture();
    let mut db = connect(&file, Access::Serve).unwrap();
    let p = Credits::open(&file).unwrap();
    let id = Uuid::new_v4();
    let busy = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    assert!(p.authorize(&request(id)).await.is_err());
    busy.rollback().unwrap();
    assert_eq!(rows(&file, "held"), 0);
    assert_eq!(p.authorize(&request(id)).await.unwrap(), Decision::Allow);
    let busy = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    assert!(p.finish(event(id, 200)).await.is_err());
    busy.rollback().unwrap();
    assert_eq!(rows(&file, "held"), 1);
    assert_eq!(rows(&file, "spent"), 0);
    p.finish(event(id, 200)).await.unwrap();
    p.finish(event(id, 200)).await.unwrap();
    assert_eq!(rows(&file, "spent"), 1);
}

#[tokio::test]
async fn read_only_snapshot_counts_cancellation_and_explicit_zero_after_restart() {
    let (_dir, file) = fixture();
    let (first, limited, last) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let p = Credits::open(&file).unwrap();
    assert_eq!(p.authorize(&request(first)).await.unwrap(), Decision::Allow);
    assert_eq!(
        p.authorize(&request(limited)).await.unwrap(),
        Decision::Limited
    );
    drop(p);

    let info = inspect::read(&file, Some(first), now_ms).unwrap();
    assert_eq!(info["available"], 0);
    assert_eq!(info["states"]["held"], 1);
    assert_eq!(info["states"]["limited"], 1);
    assert_eq!(info["reportsMissingUsage"], 0);
    assert_eq!(info["request"]["revision"], u64::MAX.to_string());
    assert_eq!(info["nextDeadlineMs"], info["request"]["deadlineMs"]);
    for field in ["status", "reportedAtMs", "usagePresent"] {
        assert_eq!(info["request"].get(field), Some(&serde_json::Value::Null));
    }

    let p = Credits::open(&file).unwrap();
    p.finish(event(first, 499)).await.unwrap();
    p.finish(event(first, 499)).await.unwrap();
    assert_eq!(p.authorize(&request(last)).await.unwrap(), Decision::Allow);
    let mut success = event(last, 200);
    success.usage = Some(Usage {
        input_tokens: 0,
        output_tokens: 0,
    });
    p.finish(success).await.unwrap();
    drop(p);

    let info = inspect::read(&file, Some(first), now_ms).unwrap();
    assert_eq!(info["records"], 3);
    assert_eq!(info["reports"], 2);
    assert_eq!(info["reported499"], 1);
    assert_eq!(info["reportsMissingUsage"], 1);
    assert_eq!(info["request"]["status"], 499);
    assert_eq!(info["request"]["usagePresent"], false);
    assert_eq!(info["request"]["state"], "released");
    assert!(info["nextDeadlineMs"].is_null());
    let info = inspect::read(&file, Some(last), now_ms).unwrap();
    assert_eq!(info["request"]["usagePresent"], true);
    assert_eq!(info["request"]["state"], "spent");
    assert_eq!(info["available"], 0);
}

#[tokio::test]
async fn observing_a_deadline_or_clock_rollback_never_sweeps_or_charges() {
    let (_dir, file) = fixture();
    let p = Credits::open(&file).unwrap();
    let id = Uuid::new_v4();
    p.authorize(&request(id)).await.unwrap();
    let mut db = p.0.lock().await;
    let (start, end): (i64, i64) = db
        .query_row("SELECT started_ms,deadline_ms FROM calls", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    let at = |ms| inspect::read(&file, Some(id), || Ok(ms)).unwrap();
    let original = fs::read(&file).unwrap();
    assert_eq!(at(start - 1)["clockBehind"], true);
    assert_eq!(at(end - 1)["heldPastDeadline"], 0);
    let info = at(end);
    assert_eq!(info["heldPastDeadline"], 1);
    assert_eq!(info["request"]["state"], "held");
    assert_eq!(info["available"], 0);
    assert_eq!(original, fs::read(&file).unwrap());

    transaction(&mut db, Operation::Sweep, || Ok(end)).unwrap();
    let info = at(end);
    assert_eq!(info["expiredWithoutReport"], 1);
    assert_eq!(info["request"]["state"], "expired");
    assert_eq!(info["available"], 1);
    transaction(&mut db, Operation::Finish(event(id, 200)), || Ok(end + 100)).unwrap();
    drop(db);
    drop(p);
    let mut db = connect(&file, Access::Serve).unwrap();
    transaction(&mut db, Operation::Finish(event(id, 200)), || Ok(end + 200)).unwrap();
    let info = at(end + 200);
    assert_eq!(info["expiredWithoutReport"], 0);
    assert_eq!(info["expiredWithReport"], 1);
    assert_eq!(info["expired2xx"], 1);
    assert_eq!(info["states"]["spent"], 0);
    assert_eq!(info["request"]["reportedAtMs"], end + 100);
    assert_eq!(info["available"], 1);
}

#[test]
fn inspection_uses_a_single_committed_snapshot_and_rejects_invalid_details() {
    let (_dir, file) = fixture();
    let mut db = connect(&file, Access::Serve).unwrap();
    let reader = connect(&file, Access::Inspect).unwrap();
    assert!(reader.execute("UPDATE account SET quota=2", []).is_err());
    let tx = db.transaction().unwrap();
    tx.execute(
        "INSERT INTO calls VALUES('id','12','policy','route','GET',1,3600001,'released',499,'bad',2)",
        [],
    ).unwrap();
    assert_eq!(inspect::read(&file, None, now_ms).unwrap()["records"], 0);
    tx.commit().unwrap();
    assert!(inspect::read(&file, None, now_ms).is_err());
    db.execute("UPDATE account SET rule='other'", []).unwrap();
    assert!(inspect::read(&file, None, now_ms).is_err());
}
