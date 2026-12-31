use super::*;
use crate::model::Service;
use std::sync::{Arc, Barrier};

fn sample(id: &str) -> Config {
    Config {
        services: vec![Service {
            id: id.into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn empty_then_publish_reopen_and_restore_as_new_revision() -> Result<()> {
    fn is_send_sync<T: Send + Sync>() {}
    is_send_sync::<History>();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("config.db");
    let initial = History::open(&path)?;
    let mode: String = initial
        .db()?
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    assert_eq!(mode, "wal");
    assert_eq!(initial.current()?, (0, Config::default()));
    assert_eq!(initial.list()?, json!([]));
    assert_eq!(initial.load(0)?, Config::default());
    assert!(initial.load(1).is_err());
    assert_eq!(initial.commit(0, &sample("blue"), "alice", "首次部署")?, 1);
    drop(initial);

    let reopened = History::open(&path)?;
    assert_eq!(reopened.current()?, (1, sample("blue")));
    reopened.commit(1, &sample("green"), "bob", "替换")?;
    reopened.commit(2, &reopened.load(1)?, "carol", "回滚至 1")?;
    assert_eq!(reopened.current()?, (3, sample("blue")));
    assert_eq!(reopened.load(2)?, sample("green"));
    let list = reopened.list()?;
    assert_eq!(list[0]["revision"], 3);
    assert_eq!(list[0]["actor"], "carol");
    assert_eq!(list[2]["reason"], "首次部署");
    chrono::DateTime::parse_from_rfc3339(list[0]["createdAt"].as_str().unwrap())?;
    assert!(list[0].get("content").is_none());
    reopened.event("alice", "certificate.import", "web")?;
    let audit = reopened.audit()?;
    assert_eq!(audit.len(), 4);
    assert_eq!(audit[0]["action"], "certificate.import");
    assert_eq!(audit[1]["createdAt"], list[0]["createdAt"]);
    assert!(!serde_json::to_string(&audit)?.contains("blue"));
    Ok(())
}

#[test]
fn only_one_independent_writer_can_publish_the_same_base() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("history.db");
    let barrier = Arc::new(Barrier::new(2));
    let first = History::open(&path)?;
    let second = History::open(&path)?;
    let workers = [first, second]
        .into_iter()
        .enumerate()
        .map(|(i, db)| {
            let sync = barrier.clone();
            std::thread::spawn(move || {
                sync.wait();
                db.commit(0, &sample(&i.to_string()), "publisher", "test")
            })
        })
        .collect::<Vec<_>>();
    let results = workers
        .into_iter()
        .map(|w| w.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let err = results.into_iter().find_map(Result::err).unwrap();
    let conflict = err.downcast_ref::<Conflict>().unwrap();
    assert_eq!((conflict.base, conflict.current), (0, 1));
    let db = History::open(&path)?;
    assert_eq!(db.current()?.0, 1);
    assert_eq!(db.audit()?.len(), 1);
    Ok(())
}

#[test]
fn audit_failure_leaves_current_revision_unchanged() -> Result<()> {
    let db = History::open(Path::new(":memory:"))?;
    db.commit(0, &sample("blue"), "alice", "first")?;
    db.db()?.execute_batch(
        "CREATE TEMP TRIGGER abort_audit BEFORE INSERT ON audit
         BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
    )?;
    assert!(db.commit(1, &sample("green"), "alice", "second").is_err());
    assert_eq!(db.current()?, (1, sample("blue")));
    assert_eq!(db.audit()?.len(), 1);
    assert!(db.load(2).is_err());
    Ok(())
}

#[test]
fn retention_and_revision_sequence_survive_pruning() -> Result<()> {
    let db = History::open(Path::new(":memory:"))?;
    for n in 0..=REVISIONS {
        db.commit(n, &sample(&n.to_string()), "alice", "publish")?;
    }
    assert_eq!(db.list()?.as_array().unwrap().len(), REVISIONS as usize);
    assert!(db.load(1).is_err());
    assert_eq!(db.load(2)?, sample("1"));
    assert_eq!(db.current()?.0, REVISIONS + 1);
    for n in 0..=AUDIT_EVENTS {
        db.event("bob", "test", &n.to_string())?;
    }
    let events = db.audit()?;
    assert_eq!(events.len(), AUDIT_EVENTS as usize);
    assert_eq!(events[0]["detail"], AUDIT_EVENTS.to_string());
    assert_eq!(events.last().unwrap()["detail"], "1");
    Ok(())
}

#[test]
fn an_invalid_saved_version_is_never_treated_as_empty() -> Result<()> {
    let db = History::open(Path::new(":memory:"))?;
    db.commit(0, &sample("blue"), "alice", "first")?;
    db.db()?.execute(
        "UPDATE revisions SET content = ?1",
        [r#"{"sensitive":true}"#],
    )?;
    let message = db.current().unwrap_err().to_string();
    assert!(!message.contains("sensitive"));
    assert!(db.load(1).is_err());
    Ok(())
}
