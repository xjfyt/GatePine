use super::*;
use crate::runtime::Snapshot;
use grants::{Admin, read};

fn login(db: &Connection, name: &str) -> DigestKey {
    let session = issue_session(db, name, "admin").unwrap();
    Sha256::digest(session).into()
}

fn setup() -> (Auth, DigestKey, Snapshot, Clock) {
    let auth = Auth::open(Path::new(":memory:")).unwrap();
    let key = {
        let db = auth.db.lock().unwrap();
        db.execute(
            "INSERT INTO users(name,password,role) VALUES ('owner','','admin'),('other','','admin')",
            [],
        ).unwrap();
        login(&db, "owner")
    };
    let config: crate::model::Config = serde_json::from_value(json!({
        "listeners": [{"id":"web","protocol":"http","bind":"127.0.0.1","port":8080}],
        "routes": [{"id":"home","listenerId":"web","host":"app.test","pathPrefix":"/",
            "action":"static","mount":"site"}]
    }))
    .unwrap();
    let snapshot = Snapshot {
        ready: true,
        revision: 7,
        index: crate::index::Index::new(&config),
        tls: crate::tls::build(&config, Path::new(".")).unwrap(),
        config: Arc::new(config),
    };
    (auth, key, snapshot, Clock::now())
}

fn input(ttl_minutes: u8) -> NewGrant {
    NewGrant {
        base_revision: 7,
        listener_id: "web".into(),
        host: "APP.Test.".into(),
        ttl_minutes,
    }
}

fn issue(db: &mut usage::Store, key: &DigestKey, active: &Snapshot, now: Clock) -> Output {
    Admin::authorize(db, key, active, now)?.issue(input(5))
}

fn guest(result: &Value) -> DigestKey {
    let token = result["token"].as_str().unwrap();
    let mut headers = HeaderMap::new();
    let auth = format!("Bearer {token}")
        .parse::<header::HeaderValue>()
        .unwrap();
    headers.insert(header::AUTHORIZATION, auth.clone());
    let digest = view_digest(&headers).unwrap();
    assert!(bearer(&headers).is_err());
    headers.append(header::AUTHORIZATION, auth);
    assert!(view_digest(&headers).is_err());
    digest
}

#[test]
fn preview_issue_list_read_and_revoke_from_another_session() {
    let (auth, key, active, now) = setup();
    let mut db = auth.db.lock().unwrap();
    let other = login(&db, "other");
    let site = Admin::authorize(&mut db, &key, &active, now)
        .unwrap()
        .preview(Preview {
            base_revision: 7,
            listener_id: "web".into(),
            host: "app.test".into(),
        })
        .unwrap()
        .0;
    assert!(db.site_grants().1.0.is_empty());
    let result = issue(&mut db, &key, &active, now).unwrap().0;
    assert_eq!(result["site"], site);
    let id = result["grant"]["id"].as_str().unwrap();
    assert!(lower_hex(id, 32));
    assert_eq!(result["grant"]["host"], "app.test");
    let list = Admin::authorize(&mut db, &other, &active, now)
        .unwrap()
        .list()
        .unwrap()
        .0;
    assert_eq!(list, json!({"revision":7,"grants":[result["grant"]]}));
    let digest = guest(&result);
    assert_eq!(
        read(&mut db, &digest, &active, now).unwrap().0,
        json!({"site":site,"expiresAt":result["grant"]["expiresAt"]})
    );
    let removed = Admin::authorize(&mut db, &other, &active, now)
        .unwrap()
        .revoke(id)
        .unwrap()
        .0;
    assert_eq!(removed, json!({"ok": true}));
    assert_eq!(read(&mut db, &digest, &active, now).unwrap_err().0, 401);
    assert_eq!(
        Admin::authorize(&mut db, &key, &active, now)
            .unwrap()
            .revoke(id)
            .unwrap_err()
            .0,
        404
    );
    drop(db);
    let events = auth.recent_audit().unwrap();
    assert_eq!(events.len(), 2);
    for (entry, actor, action) in [
        (&events[1], "owner", "token.site.grant"),
        (&events[0], "other", "token.site.revoke"),
    ] {
        assert_eq!(entry["actor"], actor);
        assert_eq!(entry["action"], action);
        assert_eq!(entry["detail"], format!("{id} · web · app.test"));
    }
}

#[test]
fn views_follow_one_session_and_its_current_account() {
    let (auth, key, active, now) = setup();
    let mut db = auth.db.lock().unwrap();
    let next = login(&db, "owner");
    let old = guest(&issue(&mut db, &key, &active, now).unwrap().0);
    let current = guest(&issue(&mut db, &next, &active, now).unwrap().0);
    db.execute("DELETE FROM credentials WHERE digest=?1", [key])
        .unwrap();
    assert_eq!(read(&mut db, &old, &active, now).unwrap_err().0, 401);
    assert!(read(&mut db, &current, &active, now).is_ok());
    revoke_all(&db, "owner").unwrap();
    let key = login(&db, "owner");
    assert_eq!(read(&mut db, &current, &active, now).unwrap_err().0, 401);
    let digest = guest(&issue(&mut db, &key, &active, now).unwrap().0);
    db.execute("UPDATE users SET disabled=1 WHERE name='owner'", [])
        .unwrap();
    assert_eq!(read(&mut db, &digest, &active, now).unwrap_err().0, 401);
    db.execute("UPDATE users SET disabled=0 WHERE name='owner'", [])
        .unwrap();
    let digest = guest(&issue(&mut db, &key, &active, now).unwrap().0);
    db.execute("UPDATE users SET role='viewer' WHERE name='owner'", [])
        .unwrap();
    assert_eq!(read(&mut db, &digest, &active, now).unwrap_err().0, 401);
}

#[test]
fn expiry_is_exclusive_on_both_clocks_and_clamped_to_the_login() {
    let (auth, key, active, now) = setup();
    let mut db = auth.db.lock().unwrap();
    for end in [
        Clock {
            utc: now.utc + chrono::Duration::minutes(5),
            ..now
        },
        Clock {
            steady: now.steady + Duration::from_secs(300),
            ..now
        },
    ] {
        let digest = guest(&issue(&mut db, &key, &active, now).unwrap().0);
        assert_eq!(read(&mut db, &digest, &active, end).unwrap_err().0, 401);
        assert!(db.site_grants().1.0.is_empty());
    }
    let seconds = now.utc.timestamp() + 120;
    db.execute(
        "UPDATE credentials SET expires=?1 WHERE digest=?2",
        params![seconds, key],
    )
    .unwrap();
    let expires = DateTime::from_timestamp(seconds, 0).unwrap();
    let result = Admin::authorize(&mut db, &key, &active, now)
        .unwrap()
        .issue(input(60))
        .unwrap()
        .0;
    assert_eq!(
        result["grant"]["expiresAt"],
        expires.to_rfc3339_opts(SecondsFormat::Millis, true)
    );
    let digest = guest(&result);
    let before = Clock {
        utc: expires - chrono::Duration::milliseconds(1),
        ..now
    };
    let end = Clock {
        utc: expires,
        ..now
    };
    assert!(read(&mut db, &digest, &active, before).is_ok());
    assert_eq!(read(&mut db, &digest, &active, end).unwrap_err().0, 401);
}

#[test]
fn full_table_preserves_live_views_and_reclaims_old_revisions() {
    let (auth, key, mut active, now) = setup();
    let mut db = auth.db.lock().unwrap();
    let digest = guest(&issue(&mut db, &key, &active, now).unwrap().0);
    for _ in 1..LIMIT {
        let created = issue(&mut db, &key, &active, now).unwrap().0;
        assert_eq!(created["grant"]["host"], "app.test");
    }
    assert_eq!(issue(&mut db, &key, &active, now).unwrap_err().0, 409);
    let list = Admin::authorize(&mut db, &key, &active, now)
        .unwrap()
        .list()
        .unwrap()
        .0;
    let all = list["grants"].as_array().unwrap();
    assert_eq!(all.len(), 64);
    assert!(
        all.windows(2)
            .all(|w| w[0]["id"].as_str() > w[1]["id"].as_str())
    );
    assert!(read(&mut db, &digest, &active, now).is_ok());
    active.revision += 1;
    assert_eq!(read(&mut db, &digest, &active, now).unwrap_err().0, 401);
    assert_eq!(issue(&mut db, &key, &active, now).unwrap_err().0, 409);
    let updated = NewGrant {
        base_revision: active.revision,
        ..input(15)
    };
    let fresh = Admin::authorize(&mut db, &key, &active, now)
        .unwrap()
        .issue(updated)
        .unwrap()
        .0;
    assert_eq!(fresh["site"]["host"], "app.test");
    assert_eq!(db.site_grants().1.0.len(), 1);
}

#[test]
fn invalid_forms_and_unready_snapshots_do_not_issue() {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    for text in [
        r#"[7,"web","app.test",5]"#,
        r#"{"baseRevision":7,"listenerId":"web","host":"app.test"}"#,
        r#"{"baseRevision":7,"listenerId":"web","host":"app.test","ttlMinutes":5,"other":true}"#,
        r#"{"baseRevision":7,"listenerId":"web","host":"app.test","ttlMinutes":5,"ttlMinutes":5}"#,
    ] {
        assert!(form::<NewGrant>(&headers, Ok(Bytes::from(text))).is_err());
    }
    let (auth, key, mut active, now) = setup();
    let mut db = auth.db.lock().unwrap();
    let actor = Admin::authorize(&mut db, &key, &active, now).unwrap();
    assert_eq!(actor.issue(input(6)).unwrap_err().0, 400);
    active.ready = false;
    assert_eq!(issue(&mut db, &key, &active, now).unwrap_err().0, 409);
    assert!(db.site_grants().1.0.is_empty());
}

#[test]
fn audit_failure_cannot_create_or_revoke_a_view() {
    let (auth, key, active, now) = setup();
    let mut db = auth.db.lock().unwrap();
    let result = issue(&mut db, &key, &active, now).unwrap().0;
    let id = result["grant"]["id"].as_str().unwrap();
    let digest = guest(&result);
    db.execute_batch(
        "CREATE TEMP TRIGGER offline BEFORE INSERT ON auth_audit
        BEGIN SELECT RAISE(ABORT, 'audit offline'); END;",
    )
    .unwrap();
    assert_eq!(issue(&mut db, &key, &active, now).unwrap_err().0, 500);
    let actor = Admin::authorize(&mut db, &key, &active, now).unwrap();
    assert_eq!(actor.revoke(id).unwrap_err().0, 500);
    assert_eq!(db.site_grants().1.0.len(), 1);
    assert!(read(&mut db, &digest, &active, now).is_ok());
}
