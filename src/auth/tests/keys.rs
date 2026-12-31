use super::*;

fn authorization(key: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {key}").parse().unwrap(),
    );
    headers
}

impl Client {
    async fn key_list(&self, owner: &str) -> Value {
        self.call("GET", "/tokens", owner, Value::Null, 200).await
    }
}

#[tokio::test]
async fn scoped_keys_are_single_display_and_rotation_does_not_revive_old_stats() {
    let app = Client::new("127.0.0.1:5000", None);
    let owner = app.setup().await;
    let input =
        json!({"name":"probe","kind":"mcp","role":"admin","ttlDays":30,"scopes":["metrics:read"]});
    let result = app.call("POST", "/tokens", &owner, input, 200).await;
    let key = result["token"].as_str().unwrap();
    let id = result["id"].as_str().unwrap();
    let path = format!("/tokens/{id}/rotate");
    let meta = app.key_list(&owner).await[0].clone();
    assert_eq!(meta["id"], id);
    assert_eq!(meta["kind"], "mcp");
    assert_eq!(meta["scopes"], json!(["metrics:read"]));
    assert_eq!(meta["useCount"], 0);
    assert!(meta["lastUsedAt"].is_null());
    assert!(!meta.to_string().contains(key));
    let created =
        chrono::DateTime::parse_from_rfc3339(meta["createdAt"].as_str().unwrap()).unwrap();
    let expires =
        chrono::DateTime::parse_from_rfc3339(meta["expiresAt"].as_str().unwrap()).unwrap();
    assert_eq!(expires.timestamp() - created.timestamp(), 30 * 86400);
    let identity = app.0.authenticate(&authorization(key)).await.unwrap();
    assert!(identity.permits("metrics:read"));
    for scope in [
        "config:read",
        "config:write",
        "certificates:write",
        "unknown",
    ] {
        assert!(!identity.permits(scope));
    }
    app.call("GET", "/me", key, Value::Null, 200).await;
    app.call("POST", &path, key, json!({}), 403).await;
    let current = app.key_list(&owner).await;
    assert_eq!(current[0]["useCount"], 2);
    assert!(current[0]["lastUsedAt"].is_string());

    // Leave another observation pending when the old secret is replaced.
    app.call("GET", "/me", key, Value::Null, 200).await;
    let rotated = app.call("POST", &path, &owner, json!({}), 200).await;
    assert_eq!(rotated["id"], id);
    let new_key = rotated["token"].as_str().unwrap();
    assert_ne!(new_key, key);
    app.call("GET", "/me", key, Value::Null, 401).await;
    assert_eq!(app.key_list(&owner).await[0], meta);
    app.call("GET", "/me", new_key, Value::Null, 200).await;
    assert_eq!(app.key_list(&owner).await[0]["useCount"], 1);
    app.call("DELETE", &format!("/tokens/{id}"), &owner, Value::Null, 200)
        .await;
    app.call("POST", &path, &owner, json!({}), 404).await;
    app.call("GET", "/me", new_key, Value::Null, 401).await;
    let log = json!(app.0.recent_audit().unwrap()).to_string();
    assert!(log.contains("token.rotate") && !log.contains(key) && !log.contains(new_key));
}

#[tokio::test]
async fn reject_invalid_grants_and_expired_rotations() {
    let app = Client::new("127.0.0.1:5000", None);
    let owner = app.setup().await;
    let session = app.0.authenticate(&authorization(&owner)).await.unwrap();
    assert!(session.permits("config:write"));
    for (field, invalid) in [
        ("ttlDays", json!(0)),
        ("ttlDays", json!(91)),
        ("ttlDays", Value::Null),
        ("kind", json!("other")),
        ("kind", Value::Null),
        ("scopes", json!(["config:write"])),
        ("scopes", json!(["missing"])),
        ("scopes", json!(["config:read", "config:read"])),
        ("scopes", json!([])),
        ("scopes", Value::Null),
    ] {
        let mut data = json!({"name":"bad","role":"viewer"});
        data[field] = invalid;
        app.call("POST", "/tokens", &owner, data, 422).await;
    }
    let create = json!({"name":"build","kind":"skill","role":"operator","scopes":["config:write"]});
    let key = app.call("POST", "/tokens", &owner, create, 200).await;
    let id = key["id"].as_str().unwrap();
    let credential = key["token"].as_str().unwrap();
    let identity = app
        .0
        .authenticate(&authorization(credential))
        .await
        .unwrap();
    assert!(identity.permits("config:write"));
    assert!(!identity.permits("config:read"));
    assert!(!identity.permits("certificates:write"));
    app.0
        .db
        .lock()
        .unwrap()
        .execute("UPDATE credentials SET expires=0 WHERE id=?1", [id])
        .unwrap();
    app.call(
        "POST",
        &format!("/tokens/{id}/rotate"),
        &owner,
        json!({}),
        404,
    )
    .await;
    app.call("GET", "/me", credential, Value::Null, 401).await;
    assert_eq!(app.key_list(&owner).await, json!([]));
}

#[tokio::test]
async fn legacy_database_carries_forward_role_and_persists_batched_counts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.db");
    let (key, digest) = generate("gp_t_").unwrap();
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE users(name TEXT PRIMARY KEY,password TEXT,role TEXT,disabled INTEGER);
             CREATE TABLE credentials(id TEXT PRIMARY KEY,digest BLOB UNIQUE,owner TEXT,label TEXT,
                     role TEXT, created TEXT, expires INTEGER);
             INSERT INTO users VALUES('alice','fixture','admin',0);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO credentials VALUES('legacy',?1,'alice','build','operator','2026-01-01',?2)",
            params![digest,Utc::now().timestamp()+3600],
        ).unwrap();
    }
    {
        let auth = Auth::open(&path).unwrap();
        for _ in 0..3 {
            let id = auth.authenticate(&authorization(&key)).await.unwrap();
            assert!(id.permits("config:write") && id.permits("metrics:read"));
            assert!(!id.permits("certificates:write"));
        }
    }
    {
        let auth = Auth::open(&path).unwrap();
        let db = auth.db.lock().unwrap();
        let stored: (String, i64) = db
            .query_row(
                "SELECT kind,use_count FROM token_meta WHERE credential='legacy'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(stored, ("automation".to_owned(), 3));
        db.execute("UPDATE token_meta SET mask=1 WHERE credential='legacy'", [])
            .unwrap();
    }
    let auth = Auth::open(&path).unwrap();
    let identity = auth.authenticate(&authorization(&key)).await.unwrap();
    assert!(identity.permits("metrics:read"));
    assert!(!identity.permits("config:write"));
    auth.db
        .lock()
        .unwrap()
        .execute("DELETE FROM token_meta", [])
        .unwrap();
    drop(auth);
    let reopened = Auth::open(&path).unwrap();
    assert!(reopened.authenticate(&authorization(&key)).await.is_err());
}
