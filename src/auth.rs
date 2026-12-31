//! Local identities, expiring management credentials and their audit history.
//! No management credential is ever accepted by the data plane.
mod accounts;
mod federation;
mod keys;
mod login;
pub(crate) mod site_grants;
#[cfg(test)]
mod tests;
mod usage;

use crate::history::audit as audit_query;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use chrono::{SecondsFormat, Utc};
use rand::{RngCore, rngs::OsRng};
use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

pub struct Auth {
    pub(crate) oidc: Option<crate::oidc::Provider>,
    oidc_auto_provision: bool,
    db: Arc<Mutex<usage::Store>>,
    attempts: Mutex<login::Attempts>,
    workers: Arc<Semaphore>,
    db_slots: Arc<Semaphore>,
    setup_digest: Option<[u8; 32]>,
}

pub struct Identity {
    pub username: String,
    pub role: String,
    scopes: Option<u8>,
    credential_id: String,
}

impl Identity {
    /// Bind positions to this login or key, independent of display names.
    /// Credential IDs and search text stay out of the public cursor.
    pub(crate) fn audit_binding(&self, filter: &audit_query::Filter) -> anyhow::Result<[u8; 32]> {
        Ok(Sha256::digest(serde_json::to_vec(&(
            &self.credential_id,
            &self.role,
            self.scopes,
            filter,
        ))?)
        .into())
    }
}

type AuthResult<T> = Result<T, Failure>;
type Output = AuthResult<Json<Value>>;
type Shared = State<Arc<Auth>>;

#[derive(Debug)]
struct Failure(StatusCode, &'static str);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl From<rusqlite::Error> for Failure {
    fn from(err: rusqlite::Error) -> Self {
        tracing::error!(code = ?err.sqlite_error_code(), "identity database error");
        internal()
    }
}

fn internal() -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, "身份服务暂时不可用")
}

fn unauthorized() -> Failure {
    Failure(StatusCode::UNAUTHORIZED, "管理凭据无效或已过期")
}

fn invalid(message: &'static str) -> Failure {
    Failure(StatusCode::UNPROCESSABLE_ENTITY, message)
}

fn conflict(message: &'static str) -> Failure {
    Failure(StatusCode::CONFLICT, message)
}

// Avoid returning request contents on a JSON decode failure.
struct Payload<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Payload<T> {
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Response> {
        Json::<T>::from_request(req, state)
            .await
            .map(|Json(data)| Self(data))
            .map_err(|_| invalid("请检查 JSON 格式和字段").into_response())
    }
}

pub fn router(auth: Arc<Auth>) -> Router {
    Router::new()
        .route("/status", get(login::status))
        .route("/bootstrap", post(login::bootstrap))
        .route("/login", post(login::login))
        .route("/me", get(me))
        .route("/logout", post(logout))
        .route("/users", get(accounts::users))
        .route(
            "/users/{username}",
            put(accounts::save).delete(accounts::remove),
        )
        .route("/tokens", get(keys::list).post(keys::create))
        .route("/tokens/{id}", delete(keys::revoke))
        .route("/tokens/{id}/rotate", post(keys::rotate))
        .layer(DefaultBodyLimit::max(8 * 1024))
        .layer(axum::middleware::map_response(no_store))
        .with_state(auth.clone())
        .merge(crate::oidc::router(auth))
}

async fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

impl Auth {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let oidc = crate::oidc::Provider::from_env()?;
        let oidc_auto_provision =
            std::env::var("GATEPINE_OIDC_AUTO_PROVISION").is_ok_and(|value| value == "true");
        let setup_digest = std::env::var("GATEPINE_BOOTSTRAP_TOKEN")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| Sha256::digest(v).into());
        #[cfg(unix)]
        if path != Path::new(":memory:") {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)?;
        }
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.execute_batch(
            "
            PRAGMA foreign_keys = ON;
            PRAGMA journal_mode = WAL;
            CREATE TABLE IF NOT EXISTS users (
                name TEXT PRIMARY KEY, password TEXT NOT NULL,
                role TEXT NOT NULL CHECK(role IN ('admin','operator','viewer')),
                disabled INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS credentials (
                id TEXT PRIMARY KEY, digest BLOB NOT NULL UNIQUE,
                owner TEXT NOT NULL REFERENCES users(name) ON DELETE CASCADE,
                label TEXT, role TEXT NOT NULL CHECK(role IN ('admin','operator','viewer')),
                created TEXT NOT NULL, expires INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS draft_owners (
                owner TEXT PRIMARY KEY REFERENCES users(name) ON DELETE CASCADE,
                id TEXT NOT NULL UNIQUE
            );
            CREATE INDEX IF NOT EXISTS credential_owner ON credentials(owner);
            CREATE TABLE IF NOT EXISTS auth_audit (
                seq INTEGER PRIMARY KEY, actor TEXT NOT NULL, action TEXT NOT NULL,
                detail TEXT NOT NULL, created TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS auth_audit_by_time ON auth_audit(created, seq);
        ",
        )?;
        keys::migrate(&mut db)?;
        federation::init(&db, oidc.as_ref().map(|provider| provider.issuer.as_str()))?;
        Ok(Self {
            oidc,
            oidc_auto_provision,
            db: Arc::new(Mutex::new(usage::Store::new(db))),
            attempts: Mutex::new(login::Attempts::default()),
            workers: Arc::new(Semaphore::new(2)),
            db_slots: Arc::new(Semaphore::new(16)),
            setup_digest,
        })
    }

    async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut usage::Store) -> AuthResult<T> + Send + 'static,
    ) -> AuthResult<T> {
        let shared = self.db.clone();
        let slot =
            self.db_slots.clone().try_acquire_owned().map_err(|_| {
                Failure(StatusCode::SERVICE_UNAVAILABLE, "身份服务繁忙，请稍后重试")
            })?;
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let mut db = shared.lock().map_err(|_| internal())?;
            f(&mut db)
        })
        .await
        .map_err(|_| internal())?
    }

    pub async fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, Response> {
        self.with_identity(headers, |_, identity| Ok(identity))
            .await
    }

    async fn with_identity<T: Send + 'static>(
        &self,
        headers: &HeaderMap,
        action: impl FnOnce(&Connection, Identity) -> AuthResult<T> + Send + 'static,
    ) -> Result<T, Response> {
        let digest = bearer(headers).map_err(IntoResponse::into_response)?;
        let weak = Arc::downgrade(&self.db);
        self.run(move |db| {
            let identity = identify(db, &digest, false)?;
            if identity.scopes.is_some() {
                db.record(digest, weak);
            }
            action(db, identity)
        })
        .await
        .map_err(IntoResponse::into_response)
    }

    pub(crate) fn audit_page(
        &self,
        filter: &audit_query::Filter,
        pos: &mut audit_query::Position,
    ) -> anyhow::Result<Vec<audit_query::Event>> {
        let db = self
            .db
            .lock()
            .map_err(|_| anyhow::anyhow!("identity database unavailable"))?;
        audit_query::read(
            db,
            |store| store,
            audit_query::Source::Identity,
            filter,
            pos,
        )
    }

    /// Synchronous for use in a blocking database task.
    pub fn recent_audit(&self) -> anyhow::Result<Vec<Value>> {
        let db = self
            .db
            .lock()
            .map_err(|_| anyhow::anyhow!("identity database unavailable"))?;
        let mut stmt = db.prepare(
            "SELECT actor,action,detail,created FROM auth_audit ORDER BY seq DESC LIMIT 200",
        )?;
        Ok(stmt
            .query_map([], |r| {
                Ok(json!({
                    "actor": r.get::<_,String>(0)?,
                    "action": r.get::<_,String>(1)?,
                    "detail": r.get::<_,String>(2)?,
                    "createdAt": r.get::<_,String>(3)?,
                }))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
}

fn revoke_all(db: &Connection, owner: &str) -> AuthResult<()> {
    db.execute("DELETE FROM credentials WHERE owner=?1", [owner])?;
    db.execute("DELETE FROM draft_owners WHERE owner=?1", [owner])?;
    Ok(())
}

// Created lazily, including for users from older databases. The marker carries
// no authority. It lets the tab recognize a different instance or recreated
// account even if both the username and configuration revision are unchanged.
fn draft_owner(db: &Connection, owner: &str) -> AuthResult<String> {
    if let Some(id) = db
        .query_row(
            "SELECT id FROM draft_owners WHERE owner=?1",
            [owner],
            |row| row.get(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    db.execute(
        "INSERT INTO draft_owners (owner,id) VALUES (?1,?2)",
        [owner, &id],
    )?;
    Ok(id)
}

type DigestKey = [u8; 32];

fn bearer_value(headers: &HeaderMap) -> AuthResult<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, value) = values
        .next()
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.split_once(' '))
        .ok_or_else(unauthorized)?;
    if values.next().is_some() || !scheme.eq_ignore_ascii_case("bearer") {
        return Err(unauthorized());
    }
    Ok(value)
}

fn bearer(headers: &HeaderMap) -> AuthResult<DigestKey> {
    let value = bearer_value(headers)?;
    if value.len() != 69 {
        return Err(unauthorized());
    }
    Ok(Sha256::digest(value).into())
}

fn identify(db: &Connection, key: &DigestKey, admin_session: bool) -> AuthResult<Identity> {
    let (name, role, credential_id, is_key, mask) = db
        .query_row(
            "SELECT u.name,c.role,c.id,c.label IS NOT NULL,t.mask
         FROM credentials c JOIN users u ON u.name=c.owner
         LEFT JOIN token_meta t ON t.credential=c.id
         WHERE c.digest=?1 AND c.expires>?2 AND NOT u.disabled",
            params![key, Utc::now().timestamp()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, bool>(3)?,
                    r.get::<_, Option<u8>>(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(unauthorized)?;
    if admin_session && (role != "admin" || is_key) {
        return Err(Failure(StatusCode::FORBIDDEN, "需要管理员会话"));
    }
    let scopes = if is_key {
        Some(mask.ok_or_else(unauthorized)?)
    } else {
        None
    };
    Ok(Identity {
        scopes,
        username: if is_key {
            format!("token:{credential_id}")
        } else {
            name
        },
        role,
        credential_id,
    })
}

fn generate(prefix: &str) -> AuthResult<(String, DigestKey)> {
    let mut bytes = [0u8; 32];
    OsRng.try_fill_bytes(&mut bytes).map_err(|_| internal())?;
    let token = format!("{prefix}{}", hex::encode(bytes));
    let digest = Sha256::digest(token.as_bytes()).into();
    Ok((token, digest))
}

fn issue_session(db: &Connection, owner: &str, role: &str) -> AuthResult<String> {
    let now = Utc::now();
    let timestamp = now.timestamp();
    db.execute("DELETE FROM credentials WHERE expires<=?1", [timestamp])?;
    db.execute("DELETE FROM credentials WHERE id IN (
        SELECT id FROM credentials WHERE owner=?1 AND label IS NULL ORDER BY rowid DESC LIMIT -1 OFFSET 15
    )", [owner])?;
    let (token, digest) = generate("gp_s_")?;
    db.execute(
        "INSERT INTO credentials(id,digest,owner,role,created,expires) VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            uuid::Uuid::new_v4().to_string(),
            digest,
            owner,
            role,
            now.to_rfc3339_opts(SecondsFormat::Millis, true),
            timestamp + 12 * 3600
        ],
    )?;
    Ok(token)
}

fn audit(db: &Connection, actor: &str, action: &str, detail: &str) -> AuthResult<()> {
    db.execute(
        "INSERT INTO auth_audit(actor,action,detail,created) VALUES(?1,?2,?3,?4)",
        params![
            actor,
            action,
            detail,
            Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
        ],
    )?;
    db.execute(
        "DELETE FROM auth_audit WHERE seq <= (SELECT MAX(seq)-2000 FROM auth_audit)",
        [],
    )?;
    Ok(())
}

async fn me(State(auth): Shared, headers: HeaderMap) -> Result<Json<Value>, Response> {
    auth.with_identity(&headers, |db, identity| {
        let mut info = json!({"username": identity.username, "role": identity.role});
        if identity.scopes.is_none() {
            info["draftOwnerId"] = json!(draft_owner(db, &identity.username)?);
        }
        Ok(Json(info))
    })
    .await
}

async fn logout(State(auth): Shared, headers: HeaderMap) -> Output {
    let key = bearer(&headers)?;
    auth.run(move |db| {
        let tx = db.transaction()?;
        let actor = identify(&tx, &key, false)?;
        tx.execute("DELETE FROM credentials WHERE digest=?1", [key])?;
        audit(&tx, &actor.username, "logout", "注销当前凭据")?;
        tx.commit()?;
        Ok(Json(json!({"ok": true})))
    })
    .await
}
