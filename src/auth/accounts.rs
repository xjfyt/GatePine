use super::*;
use axum::extract::Path as AxumPath;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UserUpdate {
    role: String,
    disabled: Option<bool>,
    password: Option<String>,
    #[serde(rename = "oidcSubject")]
    oidc_subject: Option<String>,
    #[serde(default, rename = "createOnly")]
    create_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewToken {
    name: String,
    role: String,
}

fn check_role(role: &str) -> AuthResult<()> {
    if !matches!(role, "admin" | "operator" | "viewer") {
        return Err(invalid("角色必须为 admin、operator 或 viewer"));
    }
    Ok(())
}

fn ensure_admin(db: &Connection) -> AuthResult<()> {
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM users WHERE role='admin' AND NOT disabled AND password<>'')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(conflict("至少保留一名启用本地密码的管理员"));
    }
    Ok(())
}

pub(super) async fn users(State(auth): Shared, headers: HeaderMap) -> Output {
    let key = bearer(&headers)?;
    auth.run(move |db| {
        identify(db, &key, true)?;
        let mut stmt = db.prepare(
            "SELECT u.name,u.role,u.disabled,u.password<>'',b.issuer,b.subject
             FROM users u LEFT JOIN oidc_bindings b ON b.owner=u.name ORDER BY u.name",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let mut user = json!({
                    "username": r.get::<_, String>(0)?,
                    "role": r.get::<_, String>(1)?,
                    "disabled": r.get::<_, bool>(2)?,
                    "hasPassword": r.get::<_, bool>(3)?,
                });
                if let Some(issuer) = r.get::<_, Option<String>>(4)? {
                    user["oidcIssuer"] = json!(issuer);
                    user["oidcSubject"] = json!(r.get::<_, String>(5)?);
                }
                Ok(user)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Json(Value::Array(rows)))
    })
    .await
}

pub(super) async fn save(
    State(auth): Shared,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
    Payload(user): Payload<UserUpdate>,
) -> Output {
    let key = bearer(&headers)?;
    // Reject unauthorized updates before starting a password worker.
    auth.run(move |db| identify(db, &key, true)).await?;
    login::check_name(&name)?;
    check_role(&user.role)?;
    let issuer = auth.oidc.as_ref().map(|p| p.issuer.clone());
    let hash = match user.password.filter(|p| !p.is_empty()) {
        Some(password) => Some(auth.encode_new(password).await?),
        None => None,
    };
    auth.run(move |db| {
        let tx = db.transaction()?;
        let actor = identify(&tx, &key, true)?;
        let old: Option<(String, bool)> = tx.query_row(
            "SELECT role,disabled FROM users WHERE name=?1", [&name],
            |r| Ok((r.get(0)?, r.get(1)?))
        ).optional()?;
        let disabled = user.disabled.unwrap_or_else(|| old.as_ref().is_some_and(|(_, flag)| *flag));
        if let Some((role, was_disabled)) = old {
            if user.create_only { return Err(conflict("该账号已存在")); }
            tx.execute("UPDATE users SET role=?2, disabled=?3, password=COALESCE(?4,password) WHERE name=?1",
                params![name,user.role,disabled,hash])?;
            ensure_admin(&tx)?;
            if role != user.role {
                let change = format!("{name} · {role} → {}", user.role);
                audit(&tx, &actor.username, "user.role", &change)?;
            }
            if disabled != was_disabled {
                let action = if disabled { "user.disable" } else { "user.enable" };
                audit(&tx, &actor.username, action, &name)?;
            }
            if hash.is_some() || role != user.role || disabled != was_disabled {
                tx.execute("DELETE FROM credentials WHERE owner=?1", [&name])?;
            }
        } else {
            if hash.is_none() && user.oidc_subject.as_deref().is_none_or(str::is_empty) {
                return Err(invalid("创建用户时需要设置密码或绑定 OIDC 主体"));
            }
            tx.execute("INSERT INTO users(name,role,disabled,password) VALUES(?1,?2,?3,?4)",
                params![name,user.role,disabled,hash.as_deref().unwrap_or_default()])?;
        }
        federation::replace(&tx, &actor.username, &name, issuer.as_deref(), user.oidc_subject.as_deref())?;
        let detail = format!("{name} · {} · {}{}", user.role,
            if disabled { "停用" } else { "启用" },
            if hash.is_some() { " · 设置密码" } else { "" });
        audit(&tx, &actor.username, "user.save", &detail)?;
        tx.commit()?;
        Ok(Json(json!({"username":name,"role":user.role,"disabled":disabled})))
    }).await
}

pub(super) async fn remove(
    State(auth): Shared,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Output {
    let key = bearer(&headers)?;
    auth.run(move |db| {
        let tx = db.transaction()?;
        let actor = identify(&tx, &key, true)?;
        if tx.execute("DELETE FROM users WHERE name=?1", [&name])? == 0 {
            return Err(Failure(StatusCode::NOT_FOUND, "用户不存在"));
        }
        ensure_admin(&tx)?;
        audit(&tx, &actor.username, "user.remove", &name)?;
        tx.commit()?;
        Ok(Json(json!({"ok":true})))
    })
    .await
}

pub(super) async fn tokens(State(auth): Shared, headers: HeaderMap) -> Output {
    let key = bearer(&headers)?;
    auth.run(move |db| {
        identify(db, &key, true)?;
        let mut stmt = db.prepare(
            "SELECT id,label,role,created,strftime('%Y-%m-%dT%H:%M:%SZ',expires,'unixepoch'),owner
             FROM credentials WHERE label IS NOT NULL AND expires>?1 ORDER BY rowid DESC",
        )?;
        let rows = stmt
            .query_map([Utc::now().timestamp()], |r| {
                Ok(json!({
                    "id":r.get::<_,String>(0)?, "name":r.get::<_,String>(1)?,
                    "role":r.get::<_,String>(2)?, "createdAt":r.get::<_,String>(3)?,
                    "expiresAt":r.get::<_,String>(4)?, "owner":r.get::<_,String>(5)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Json(Value::Array(rows)))
    })
    .await
}

pub(super) async fn create_token(
    State(auth): Shared,
    headers: HeaderMap,
    Payload(input): Payload<NewToken>,
) -> Output {
    let key = bearer(&headers)?;
    auth.run(move |db| {
        let tx = db.transaction()?;
        let actor = identify(&tx, &key, true)?;
        check_role(&input.role)?;
        let label = input.name.trim();
        if label.is_empty() || label.chars().count() > 64 || label.chars().any(char::is_control) {
            return Err(invalid("令牌名称需要 1–64 个有效字符"));
        }
        let token = issue(&tx, &actor.username, &input.role, Some(label))?;
        audit(
            &tx,
            &actor.username,
            "token.create",
            &format!("{label} · {}", input.role),
        )?;
        tx.commit()?;
        Ok(Json(json!({"token":token})))
    })
    .await
}

pub(super) async fn revoke(
    State(auth): Shared,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Output {
    let key = bearer(&headers)?;
    auth.run(move |db| {
        let tx = db.transaction()?;
        let actor = identify(&tx, &key, true)?;
        if tx.execute(
            "DELETE FROM credentials WHERE id=?1 AND label IS NOT NULL",
            [&id],
        )? == 0
        {
            return Err(Failure(StatusCode::NOT_FOUND, "服务令牌不存在"));
        }
        audit(&tx, &actor.username, "token.revoke", &id)?;
        tx.commit()?;
        Ok(Json(json!({"ok":true})))
    })
    .await
}
