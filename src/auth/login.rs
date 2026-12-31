use super::*;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{Extension, extract::ConnectInfo};
use serde::Deserialize;
use std::{
    collections::VecDeque,
    net::{IpAddr, SocketAddr},
    time::Instant,
};
use subtle::ConstantTimeEq;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Login {
    username: String,
    password: String,
    #[serde(default)]
    bootstrap_token: String,
}

type Peer = Option<Extension<ConnectInfo<SocketAddr>>>;

fn ip(peer: Peer) -> Option<IpAddr> {
    peer.map(|Extension(ConnectInfo(addr))| addr.ip().to_canonical())
}

// Forwarding headers never grant local privileges, even on a loopback proxy.
fn direct_peer(peer: Peer, headers: &HeaderMap) -> Option<IpAddr> {
    ip(peer).filter(|_| {
        !["forwarded", "x-forwarded-for", "x-real-ip"]
            .iter()
            .any(|h| headers.contains_key(*h))
    })
}

fn limited() -> Failure {
    Failure(StatusCode::TOO_MANY_REQUESTS, "请求过于频繁，请稍后重试")
}

// Track a rolling minute of attempts, never an unbounded username/IP map.
#[derive(Default)]
pub(super) struct Attempts(VecDeque<(Instant, Option<IpAddr>, String)>);

impl Attempts {
    fn admit(&mut self, addr: Option<IpAddr>, name: &str) -> AuthResult<()> {
        let now = Instant::now();
        while self
            .0
            .front()
            .is_some_and(|(time, ..)| now.duration_since(*time) >= Duration::from_secs(60))
        {
            self.0.pop_front();
        }
        if self.0.len() >= 48
            || self.0.iter().filter(|(_, a, _)| *a == addr).count() >= 16
            || self.0.iter().filter(|(_, _, n)| n == name).count() >= 8
        {
            return Err(limited());
        }
        self.0.push_back((now, addr, name.to_owned()));
        Ok(())
    }
}

pub(super) fn check_name(name: &str) -> AuthResult<()> {
    if name.is_empty()
        || name.len() > 64
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(invalid("账号需为 1–64 位字母、数字、点、下划线或短横线"));
    }
    Ok(())
}

fn encode(password: &str) -> AuthResult<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| internal())
}

impl Auth {
    /// A cancelled HTTP request must not release a worker until its KDF finishes.
    async fn kdf<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> AuthResult<T> + Send + 'static,
    ) -> AuthResult<T> {
        let permit = self
            .workers
            .clone()
            .try_acquire_owned()
            .map_err(|_| limited())?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            job()
        })
        .await
        .map_err(|_| internal())?
    }

    pub(super) async fn encode_new(&self, password: String) -> AuthResult<String> {
        if !(12..=256).contains(&password.chars().count()) || password.trim().is_empty() {
            return Err(invalid("新密码需要 12–256 个字符，不能全为空白"));
        }
        self.kdf(move || encode(&password)).await
    }

    fn admit(&self, addr: Option<IpAddr>, username: &str) -> AuthResult<()> {
        check_name(username)?;
        self.attempts
            .lock()
            .map_err(|_| internal())?
            .admit(addr, username)
    }

    fn check_bootstrap(&self, addr: Option<IpAddr>, supplied: &str) -> AuthResult<()> {
        match self.setup_digest {
            Some(expected) => {
                let actual: DigestKey = Sha256::digest(supplied).into();
                if !bool::from(expected.ct_eq(&actual)) {
                    return Err(Failure(StatusCode::FORBIDDEN, "请提供正确的初始化令牌"));
                }
            }
            None if !addr.is_some_and(|ip| ip.is_loopback()) => {
                return Err(Failure(
                    StatusCode::FORBIDDEN,
                    "请在本机初始化或配置 GATEPINE_BOOTSTRAP_TOKEN",
                ));
            }
            None => {}
        }
        Ok(())
    }
}

pub(super) fn initialized(db: &Connection) -> AuthResult<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))?)
}

pub(super) async fn status(State(auth): Shared, peer: Peer, headers: HeaderMap) -> Output {
    let ready = auth.run(|db| initialized(db)).await?;
    let remote = !direct_peer(peer, &headers).is_some_and(|ip| ip.is_loopback());
    let mut info = json!({
        "initialized": ready,
        "version": env!("CARGO_PKG_VERSION"),
        "requiresBootstrapToken": !ready && (remote || auth.setup_digest.is_some()),
    });
    if let Some(provider) = auth.oidc.as_ref().filter(|_| ready) {
        info["oidc"] = json!({
            "issuer": provider.issuer,
            "label": provider.label,
            "loginUrl": "/admin/v1/oidc/login"
        });
    }
    Ok(Json(info))
}

pub(super) async fn bootstrap(
    State(auth): Shared,
    peer: Peer,
    headers: HeaderMap,
    Payload(login): Payload<Login>,
) -> Output {
    let addr = direct_peer(peer, &headers);
    let name = login.username;
    auth.admit(addr, &name)?;
    if auth.run(|db| initialized(db)).await? {
        return Err(conflict("管理员已初始化，请直接登录"));
    }
    auth.check_bootstrap(addr, &login.bootstrap_token)?;
    let hash = auth.encode_new(login.password).await?;
    auth.run(move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if initialized(&tx)? {
            return Err(conflict("管理员已初始化，请直接登录"));
        }
        tx.execute(
            "INSERT INTO users(name,password,role) VALUES(?1,?2,'admin')",
            params![name, hash],
        )?;
        let token = issue_session(&tx, &name, "admin")?;
        audit(&tx, &name, "bootstrap", "建立首个管理员")?;
        tx.commit()?;
        Ok(Json(json!({"token":token,"username":name,"role":"admin"})))
    })
    .await
}

pub(super) async fn login(
    State(auth): Shared,
    peer: Peer,
    Payload(login): Payload<Login>,
) -> Output {
    let name = login.username;
    auth.admit(ip(peer), &name)?;
    let lookup = name.clone();
    let hash: Option<String> = auth
        .run(move |db| {
            Ok(db
                .query_row(
                    "SELECT password FROM users WHERE name=?1 AND NOT disabled AND password<>''",
                    [lookup],
                    |r| r.get(0),
                )
                .optional()?)
        })
        .await?;
    let password = login.password;
    let verified = auth
        .kdf(move || {
            let Some(hash) = hash else {
                // Unknown and disabled identities incur the same expensive KDF.
                encode(&password)?;
                return Ok(None);
            };
            let parsed = PasswordHash::new(&hash).map_err(|_| internal())?;
            Ok(Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
                .then_some(hash))
        })
        .await?;

    auth.run(move |db| {
        let tx = db.transaction()?;
        // Account may have been disabled or reset while the KDF was running.
        let role: Option<String> = tx
            .query_row(
                "SELECT role FROM users WHERE name=?1 AND password=?2 AND NOT disabled",
                params![name, verified],
                |r| r.get(0),
            )
            .optional()?;
        let Some(role) = role else {
            audit(&tx, "anonymous", "login.denied", "登录失败")?;
            tx.commit()?;
            return Err(Failure(StatusCode::UNAUTHORIZED, "账号或密码错误"));
        };
        let token = issue_session(&tx, &name, &role)?;
        audit(&tx, &name, "login", "建立管理会话")?;
        tx.commit()?;
        Ok(Json(json!({"token":token,"username":name,"role":role})))
    })
    .await
}
