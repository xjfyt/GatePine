//! Local authorization after successful protocol verification. Issuer and
//! subject are exact, case-sensitive identifiers. Email is never an account key.
use super::*;

pub(super) fn init(db: &Connection, issuer: Option<&str>) -> anyhow::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS oidc_bindings (
            issuer TEXT NOT NULL, subject TEXT NOT NULL,
            owner TEXT UNIQUE REFERENCES users(name) ON DELETE SET NULL,
            PRIMARY KEY (issuer, subject)
        );
        CREATE TABLE IF NOT EXISTS oidc_sessions (
            credential TEXT PRIMARY KEY REFERENCES credentials(id) ON DELETE CASCADE,
            issuer TEXT NOT NULL
        );",
    )?;
    // Retire SSO sessions if the trusted issuer changed or was turned off.
    // A passwordless account also loses its service credentials because its
    // sole identity provider is no longer trusted by this instance.
    db.execute(
        "DELETE FROM credentials WHERE id IN (
            SELECT credential FROM oidc_sessions WHERE issuer IS NOT ?1
        ) OR owner IN (
            SELECT u.name FROM users u JOIN oidc_bindings b ON b.owner=u.name
            WHERE u.password='' AND b.issuer IS NOT ?1
        )",
        [issuer],
    )?;
    Ok(())
}

fn validate(subject: &str) -> AuthResult<()> {
    if subject.is_empty()
        || subject.len() > 255
        || !subject.is_ascii()
        || subject.trim() != subject
        || subject.chars().any(char::is_control)
    {
        return Err(invalid(
            "OIDC 主体须为 1–255 位可打印 ASCII 字符，首尾不能有空格",
        ));
    }
    Ok(())
}

/// None = not yet seen, Some(None) = deliberately unbound or deleted.
/// A disabled or retired subject cannot re-enrol through automatic provisioning.
fn lookup(db: &Connection, issuer: &str, sub: &str) -> AuthResult<Option<Option<String>>> {
    Ok(db
        .query_row(
            "SELECT owner FROM oidc_bindings WHERE issuer=?1 AND subject=?2",
            params![issuer, sub],
            |r| r.get(0),
        )
        .optional()?)
}

fn bind(db: &Connection, issuer: &str, subject: &str, owner: &str) -> AuthResult<()> {
    let changed = db.execute(
        "INSERT INTO oidc_bindings(issuer,subject,owner) VALUES (?1,?2,?3)
         ON CONFLICT (issuer,subject) DO UPDATE SET owner=excluded.owner WHERE owner IS NULL",
        params![issuer, subject, owner],
    )?;
    if changed != 1 {
        return Err(conflict("该 OIDC 主体已经关联其他账号"));
    }
    Ok(())
}

// Run inside the same transaction as the local account edit. Omission means
// unchanged, an empty string explicitly removes the binding.
pub(super) fn replace(
    db: &Connection,
    actor: &str,
    owner: &str,
    issuer: Option<&str>,
    requested: Option<&str>,
) -> AuthResult<()> {
    let Some(subject) = requested else {
        return Ok(());
    };
    let old: Option<(String, String)> = db
        .query_row(
            "SELECT issuer,subject FROM oidc_bindings WHERE owner=?1",
            [owner],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((old_issuer, old_subject)) = old {
        if issuer == Some(&old_issuer) && subject == old_subject {
            return Ok(());
        }
        db.execute(
            "UPDATE oidc_bindings SET owner=NULL WHERE owner=?1",
            [owner],
        )?;
        audit(db, actor, "oidc.unbind", owner)?;
    } else if subject.is_empty() {
        return Ok(());
    }
    if subject.is_empty() {
        let has_password: bool = db.query_row(
            "SELECT password<>'' FROM users WHERE name=?1",
            [owner],
            |r| r.get(0),
        )?;
        if !has_password {
            return Err(conflict("请先为该账号设置本地密码，再解除 OIDC 绑定"));
        }
    } else {
        validate(subject)?;
        let issuer = issuer.ok_or_else(|| invalid("未配置 OIDC，不能新增绑定"))?;
        bind(db, issuer, subject, owner)?;
        audit(db, actor, "oidc.bind", owner)?;
    }
    db.execute("DELETE FROM credentials WHERE owner=?1", [owner])?;
    Ok(())
}

fn account(
    db: &Connection,
    issuer: &str,
    subject: &str,
    auto: bool,
) -> AuthResult<Option<(String, String)>> {
    match lookup(db, issuer, subject)? {
        Some(Some(name)) => Ok(db
            .query_row(
                "SELECT name,role FROM users WHERE name=?1 AND NOT disabled",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?),
        Some(None) => Ok(None),
        None if auto => {
            let name = format!("oidc-{}", uuid::Uuid::new_v4().simple());
            // An empty password column is a disabled password login, never a
            // valid hash. Local authentication also excludes it in its query.
            db.execute(
                "INSERT INTO users(name,password,role) VALUES(?1,'','viewer')",
                [&name],
            )?;
            bind(db, issuer, subject, &name)?;
            audit(db, &name, "oidc.provision", "自动创建只读账号")?;
            Ok(Some((name, "viewer".to_owned())))
        }
        None => Ok(None),
    }
}

impl Auth {
    /// Only the OIDC protocol layer may provide an issuer and verified subject.
    /// No browser-supplied email, role or username is considered here.
    pub(crate) async fn finish_oidc(
        &self,
        issuer: String,
        subject: String,
    ) -> Result<Json<Value>, Response> {
        let auto = self.oidc_auto_provision;
        let trusted = self.oidc.as_ref().is_some_and(|p| p.issuer == issuer);
        self.run(move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let granted = if trusted && validate(&subject).is_ok() && login::initialized(&tx)? {
                account(&tx, &issuer, &subject, auto)?
            } else {
                None
            };
            let Some((owner,role)) = granted else {
                audit(&tx, "anonymous", "oidc.denied", "未获本地账号授权")?;
                tx.commit()?;
                return Err(Failure(StatusCode::FORBIDDEN, "此身份尚未获得管理台授权，请联系管理员"));
            };
            let token = issue_session(&tx, &owner, &role)?;
            let digest: DigestKey = Sha256::digest(token.as_bytes()).into();
            tx.execute(
                "INSERT INTO oidc_sessions(credential,issuer) SELECT id,?1 FROM credentials WHERE digest=?2",
                params![issuer,digest],
            )?;
            audit(&tx, &owner, "oidc.login", "通过 OIDC 建立管理会话")?;
            tx.commit()?;
            Ok(Json(json!({"token": token, "username":owner, "role":role})))
        }).await.map_err(IntoResponse::into_response)
    }
}
