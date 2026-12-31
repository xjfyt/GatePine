use super::*;
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
};
use std::net::SocketAddr;
use tower::ServiceExt;

struct Client(Arc<Auth>, Router);

impl Client {
    fn new(peer: &str, secret: Option<&str>) -> Self {
        let mut auth = Auth::open(Path::new(":memory:")).unwrap();
        auth.setup_digest = secret.map(|s| Sha256::digest(s).into());
        let auth = Arc::new(auth);
        let app = router(auth.clone()).layer(axum::Extension(ConnectInfo(
            peer.parse::<SocketAddr>().unwrap(),
        )));
        Self(auth, app)
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        token: &str,
        payload: Value,
        expected: u16,
    ) -> Value {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if !token.is_empty() {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let res = self
            .1
            .clone()
            .oneshot(req.body(Body::from(payload.to_string())).unwrap())
            .await
            .unwrap();
        let code = res.status();
        assert_eq!(res.headers()["cache-control"], "no-store");
        let body: Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 100_000).await.unwrap()).unwrap();
        assert_eq!(code.as_u16(), expected, "{uri} {body}");
        if expected >= 400 {
            assert!(body["error"].is_string());
        }
        body
    }

    async fn setup(&self) -> String {
        self.call(
            "POST",
            "/bootstrap",
            "",
            json!({"username":"owner","password":"example-pass-test"}),
            200,
        )
        .await["token"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

#[tokio::test]
async fn bootstrap_checks_socket_token_and_single_initialization() {
    let remote = Client::new("192.0.2.10:3000", None);
    let login = json!({"username":"owner","password":"example-pass-test"});
    assert_eq!(
        remote.call("GET", "/status", "", Value::Null, 200).await["requiresBootstrapToken"],
        true
    );
    remote
        .call("POST", "/bootstrap", "", login.clone(), 403)
        .await;
    let configured = Client::new("[::1]:3000", Some("sample-setup-secret"));
    configured
        .call("POST", "/bootstrap", "", login.clone(), 403)
        .await;
    let mut setup = login.clone();
    setup["bootstrapToken"] = json!("sample-setup-secret");
    configured.call("POST", "/bootstrap", "", setup, 200).await;
    configured.call("POST", "/bootstrap", "", login, 409).await;
    assert_eq!(
        configured
            .call("GET", "/status", "", Value::Null, 200)
            .await["initialized"],
        true
    );
}

#[tokio::test]
async fn account_and_session_lifecycle() {
    let app = Client::new("127.0.0.1:5000", None);
    app.call(
        "POST",
        "/bootstrap",
        "",
        json!({"username":"owner","password":"short"}),
        422,
    )
    .await;
    let token = app.setup().await;
    app.call("DELETE", "/users/owner", &token, Value::Null, 409)
        .await;
    app.call(
        "PUT",
        "/users/owner",
        &token,
        json!({"role":"admin","disabled":true}),
        409,
    )
    .await;
    app.call("PUT", "/users/owner", &token, json!({"role":"viewer"}), 409)
        .await;
    app.call("PUT", "/users/new", &token, json!({"role":"unknown"}), 422)
        .await;
    app.call("GET", "/users", "", Value::Null, 401).await;
    app.call(
        "PUT",
        "/users/new",
        &token,
        json!({"role":"viewer","password":"example-read-test"}),
        200,
    )
    .await;
    let login = json!({"username":"new","password":"example-read-test"});
    app.call(
        "PUT",
        "/users/new",
        &token,
        json!({"role":"admin","createOnly":true}),
        409,
    )
    .await;
    let viewer = app.call("POST", "/login", "", login.clone(), 200).await;
    let viewer = viewer["token"].as_str().unwrap();
    assert_eq!(
        app.call("GET", "/me", viewer, Value::Null, 200).await["role"],
        "viewer"
    );
    app.call("GET", "/users", viewer, Value::Null, 403).await;
    app.call(
        "POST",
        "/tokens",
        viewer,
        json!({"name":"test","role":"viewer"}),
        403,
    )
    .await;
    app.call(
        "PUT",
        "/users/new",
        &token,
        json!({"role":"viewer","disabled":true}),
        200,
    )
    .await;
    app.call("GET", "/me", viewer, Value::Null, 401).await;
    app.call("POST", "/login", "", login, 401).await;
    app.call("DELETE", "/users/new", &token, Value::Null, 200)
        .await;
    let data = app.call("GET", "/users", &token, Value::Null, 200).await;
    assert_eq!(data.as_array().unwrap().len(), 1);
    assert!(!data.to_string().contains("password"));
    app.call("POST", "/logout", &token, Value::Null, 200).await;
    app.call("GET", "/me", &token, Value::Null, 401).await;
    let audit = json!(app.0.recent_audit().unwrap()).to_string();
    assert!(audit.contains("login.denied"));
    assert!(!audit.contains(&token) && !audit.contains("example-"));
}

#[tokio::test]
async fn draft_owner_is_stable_for_sessions_but_not_for_recreated_accounts() {
    let app = Client::new("127.0.0.1:5000", None);
    let admin = app.setup().await;
    let account = json!({"role":"operator","password":"example-read-test"});
    let credentials = json!({"username":"editor","password":"example-read-test"});
    let mut owners = vec![];
    for action in ["create", "relogin", "reset", "recreate"] {
        if action == "recreate" {
            app.call("DELETE", "/users/editor", &admin, Value::Null, 200)
                .await;
        }
        if action != "relogin" {
            app.call("PUT", "/users/editor", &admin, account.clone(), 200)
                .await;
        }
        let session = app
            .call("POST", "/login", "", credentials.clone(), 200)
            .await;
        let token = session["token"].as_str().unwrap();
        let info = app.call("GET", "/me", token, Value::Null, 200).await;
        let owner = info["draftOwnerId"].as_str().unwrap();
        assert_eq!(owner.len(), 32);
        assert!(owner.bytes().all(|b| b.is_ascii_hexdigit()));
        owners.push(owner.to_owned());
        app.call("POST", "/logout", token, Value::Null, 200).await;
    }
    assert_eq!(owners[0], owners[1]);
    assert_ne!(owners[1], owners[2]);
    assert_ne!(owners[2], owners[3]);
}

#[tokio::test]
async fn service_credential_is_shown_once_and_revocable() {
    let app = Client::new("127.0.0.1:5000", None);
    let owner = app.setup().await;
    let req = json!({"name":"automation","role":"admin"});
    let credential = app.call("POST", "/tokens", &owner, req.clone(), 200).await;
    let token = credential["token"].as_str().unwrap();
    let tokens = app.call("GET", "/tokens", &owner, Value::Null, 200).await;
    let id = tokens[0]["id"].as_str().unwrap();
    assert!(!tokens.to_string().contains(token));
    let info = app.call("GET", "/me", token, Value::Null, 200).await;
    assert_eq!(info["username"], format!("token:{id}"));
    assert!(info.get("draftOwnerId").is_none());
    app.call("GET", "/users", token, Value::Null, 403).await;
    app.call("DELETE", &format!("/tokens/{id}"), &owner, Value::Null, 200)
        .await;
    app.call("GET", "/me", token, Value::Null, 401).await;
    let next = app.call("POST", "/tokens", &owner, req, 200).await;
    app.call(
        "PUT",
        "/users/owner",
        &owner,
        json!({"role":"admin","password":"replaced-pass-test"}),
        200,
    )
    .await;
    app.call(
        "GET",
        "/me",
        next["token"].as_str().unwrap(),
        Value::Null,
        401,
    )
    .await;
    app.call("GET", "/me", &owner, Value::Null, 401).await;
}

#[tokio::test]
async fn expired_sessions_are_denied_and_attempts_are_limited() {
    let app = Client::new("127.0.0.1:5000", None);
    let owner = app.setup().await;
    app.0
        .db
        .lock()
        .unwrap()
        .execute("UPDATE credentials SET expires=0", [])
        .unwrap();
    app.call("GET", "/me", &owner, Value::Null, 401).await;
    let payload = json!({"username":"test","password":"invalid"});
    for _ in 0..8 {
        app.call("POST", "/bootstrap", "", payload.clone(), 409)
            .await;
    }
    app.call("POST", "/bootstrap", "", payload, 429).await;
}

mod keys;
mod oidc;
