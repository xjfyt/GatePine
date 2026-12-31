use super::*;

const ISSUER: &str = "https://id.example.test/tenant";

fn client(auto: bool) -> Client {
    let mut auth = Auth::open(Path::new(":memory:")).unwrap();
    auth.setup_digest = None;
    auth.oidc = Some(crate::oidc::Provider::fixture(ISSUER));
    auth.oidc_auto_provision = auto;
    let auth = Arc::new(auth);
    let app = router(auth.clone()).layer(axum::Extension(ConnectInfo(
        "127.0.0.1:4001".parse::<SocketAddr>().unwrap(),
    )));
    Client(auth, app)
}

impl Client {
    async fn sso(&self, subject: &str) -> Value {
        self.0
            .finish_oidc(ISSUER.to_owned(), subject.to_owned())
            .await
            .unwrap()
            .0
    }

    async fn denied(&self, issuer: &str, subject: &str) {
        let result = self
            .0
            .finish_oidc(issuer.to_owned(), subject.to_owned())
            .await;
        assert_eq!(result.unwrap_err().status(), StatusCode::FORBIDDEN);
    }

    async fn update(&self, admin: &str, name: &str, data: Value, status: u16) {
        self.call("PUT", &format!("/users/{name}"), admin, data, status)
            .await;
    }
}

#[tokio::test]
async fn explicit_subject_grants_local_role_and_obeys_revocation() {
    let app = client(false);
    assert!(
        app.call("GET", "/status", "", Value::Null, 200)
            .await
            .get("oidc")
            .is_none()
    );
    let owner = app.setup().await;
    let info = app.call("GET", "/status", "", Value::Null, 200).await;
    assert_eq!(info["oidc"]["issuer"], ISSUER);
    assert_eq!(info["oidc"]["loginUrl"], "/admin/v1/oidc/login");
    app.denied(ISSUER, "owner").await;
    app.update(
        &owner,
        "ops",
        json!({"role":"operator","oidcSubject":"A-123"}),
        200,
    )
    .await;
    app.denied("https://other.example", "A-123").await;
    app.denied(ISSUER, "a-123").await;
    app.update(
        &owner,
        "dup",
        json!({"role":"admin","oidcSubject":"A-123"}),
        409,
    )
    .await;
    let users = app.call("GET", "/users", &owner, Value::Null, 200).await;
    assert_eq!(users.as_array().unwrap().len(), 2);
    let user = &users[0];
    assert_eq!(user["oidcIssuer"], ISSUER);
    assert_eq!(user["oidcSubject"], "A-123");
    assert_eq!(user["hasPassword"], false);
    let session = app.sso("A-123").await;
    assert_eq!(session["role"], "operator");
    assert_eq!(session["username"], "ops");
    let token = session["token"].as_str().unwrap();
    app.call("GET", "/users", token, Value::Null, 403).await;
    app.update(&owner, "ops", json!({"role":"viewer"}), 200)
        .await;
    app.call("GET", "/me", token, Value::Null, 401).await;
    let viewer = app.sso("A-123").await;
    assert_eq!(viewer["role"], "viewer");
    app.call(
        "POST",
        "/logout",
        viewer["token"].as_str().unwrap(),
        Value::Null,
        200,
    )
    .await;
    app.call(
        "GET",
        "/me",
        viewer["token"].as_str().unwrap(),
        Value::Null,
        401,
    )
    .await;
    let logs = json!(app.0.recent_audit().unwrap()).to_string();
    assert!(logs.contains("oidc.login") && logs.contains("oidc.denied"));
    assert!(!logs.contains("A-123") && !logs.contains(token));
}

#[tokio::test]
async fn auto_provision_cannot_claim_local_accounts_or_bypass_disable_and_delete() {
    let app = client(true);
    app.denied(ISSUER, "owner").await;
    let owner = app.setup().await;
    let viewer = app.sso("owner").await;
    assert_eq!(viewer["role"], "viewer");
    let name = viewer["username"].as_str().unwrap();
    assert!(name.starts_with("oidc-"));
    assert_eq!(app.sso("owner").await["username"], name);
    app.call(
        "POST",
        "/login",
        "",
        json!({"username":name,"password":""}),
        401,
    )
    .await;
    app.update(&owner, name, json!({"role":"admin"}), 200).await;
    app.call("DELETE", "/users/owner", &owner, Value::Null, 409)
        .await;
    app.update(&owner, name, json!({"role":"admin","disabled":true}), 200)
        .await;
    app.denied(ISSUER, "owner").await;
    app.update(&owner, name, json!({"role":"operator"}), 200)
        .await;
    app.denied(ISSUER, "owner").await;
    app.update(
        &owner,
        name,
        json!({"role":"operator","disabled":false}),
        200,
    )
    .await;
    assert_eq!(app.sso("owner").await["role"], "operator");
    let events = json!(app.0.recent_audit().unwrap()).to_string();
    for name in ["user.disable", "user.enable", "user.role"] {
        assert!(events.contains(name));
    }
    app.call(
        "DELETE",
        &format!("/users/{name}"),
        &owner,
        Value::Null,
        200,
    )
    .await;
    app.denied(ISSUER, "owner").await;
    app.update(
        &owner,
        "manual",
        json!({"role":"operator","oidcSubject":"owner"}),
        200,
    )
    .await;
    assert_eq!(app.sso("owner").await["username"], "manual");
}

#[tokio::test]
async fn unlink_needs_password_and_invalidates_retired_subjects() {
    let app = client(true);
    let owner = app.setup().await;
    for subject in [" x", "é", "x\n", &"x".repeat(256)] {
        app.update(
            &owner,
            "member",
            json!({"role":"viewer","oidcSubject":subject}),
            422,
        )
        .await;
    }
    app.update(
        &owner,
        "member",
        json!({"role":"viewer","oidcSubject":"alpha"}),
        200,
    )
    .await;
    app.update(
        &owner,
        "member",
        json!({"role":"viewer","oidcSubject":""}),
        409,
    )
    .await;
    let previous = app.sso("alpha").await;
    app.update(
        &owner,
        "member",
        json!({"role":"viewer","oidcSubject":"beta"}),
        200,
    )
    .await;
    app.call(
        "GET",
        "/me",
        previous["token"].as_str().unwrap(),
        Value::Null,
        401,
    )
    .await;
    app.denied(ISSUER, "alpha").await;
    app.update(
        &owner,
        "member",
        json!({"role":"viewer","oidcSubject":"","password":"test-passphrase-01"}),
        200,
    )
    .await;
    app.denied(ISSUER, "beta").await;
    app.call(
        "POST",
        "/login",
        "",
        json!({"username":"member","password":"test-passphrase-01"}),
        200,
    )
    .await;
}

#[tokio::test]
async fn issuer_change_invalidates_sso_only() {
    let app = client(true);
    let owner = app.setup().await;
    app.update(
        &owner,
        "admin-sso",
        json!({"role":"admin","oidcSubject":"example-id"}),
        200,
    )
    .await;
    let session = app.sso("example-id").await;
    let token = session["token"].as_str().unwrap();
    let managed = app
        .call(
            "POST",
            "/tokens",
            token,
            json!({"name":"for-idp","role":"viewer"}),
            200,
        )
        .await;
    let service = managed["token"].as_str().unwrap();
    federation::init(&app.0.db.lock().unwrap(), Some(ISSUER)).unwrap();
    app.call("GET", "/me", token, Value::Null, 200).await;
    app.call("GET", "/me", service, Value::Null, 200).await;
    federation::init(&app.0.db.lock().unwrap(), Some("https://next.example")).unwrap();
    app.call("GET", "/me", service, Value::Null, 401).await;
    app.call("GET", "/me", token, Value::Null, 401).await;
    app.call("GET", "/me", &owner, Value::Null, 200).await;
}
