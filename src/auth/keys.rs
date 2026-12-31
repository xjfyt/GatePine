//! Management keys. Kind is a display category and never grants authorization.
//! Stable bit assignments are persisted in token_meta.
use super::*;
use axum::extract::Path as AxumPath;
use serde::{Deserialize, Deserializer};

pub(super) const MAX_KEYS: usize = 256;
const SCOPES: [(&str, u8); 5] = [
    ("metrics:read", 1),
    ("config:read", 2),
    ("audit:read", 4),
    ("config:write", 8),
    ("certificates:write", 16),
];

fn role_mask(role: &str) -> u8 {
    match role {
        "viewer" => 7,
        "operator" => 15,
        "admin" => 31,
        _ => 0,
    }
}

fn bit(scope: &str) -> u8 {
    SCOPES
        .iter()
        .find(|(name, _)| scope == *name)
        .map_or(0, |(_, value)| *value)
}

fn names(mask: u8) -> Vec<&'static str> {
    SCOPES
        .iter()
        .filter_map(|(name, bit)| (mask & bit != 0).then_some(*name))
        .collect()
}

impl Identity {
    /// Sessions still go through the route's role checks. A key additionally
    /// needs the exact named grant; write never implies read.
    pub fn permits(&self, scope: &str) -> bool {
        self.scopes
            .is_none_or(|mask| mask & role_mask(&self.role) & bit(scope) != 0)
    }
}

pub(super) fn migrate(db: &mut Connection) -> anyhow::Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='token_meta')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        // Backfill only when first upgrading. A missing row after migration
        // must never silently widen a restricted key to all role permissions.
        tx.execute_batch(
            "CREATE TABLE token_meta (
                credential TEXT PRIMARY KEY REFERENCES credentials(id) ON DELETE CASCADE,
                kind TEXT NOT NULL CHECK(kind IN ('automation','mcp','skill')),
                mask INTEGER NOT NULL CHECK(mask BETWEEN 1 AND 31),
                use_count INTEGER NOT NULL DEFAULT 0,
                last_used TEXT
            );
            INSERT INTO token_meta(credential,kind,mask)
            SELECT id,'automation',CASE role WHEN 'admin' THEN 31 WHEN 'operator' THEN 15 ELSE 7 END
            FROM credentials WHERE label IS NOT NULL;",
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct NewKey {
    name: String,
    role: String,
    #[serde(default = "default_kind")]
    kind: String,
    #[serde(default = "default_ttl")]
    ttl_days: u8,
    #[serde(default, deserialize_with = "present_scopes")]
    scopes: Option<Vec<String>>,
}

fn default_kind() -> String {
    "automation".into()
}
fn default_ttl() -> u8 {
    90
}

fn present_scopes<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(d).map(Some)
}

impl NewKey {
    fn validate(&self) -> AuthResult<u8> {
        accounts::check_role(&self.role)?;
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            return Err(invalid("密钥名称需要 1–64 个有效字符"));
        }
        if !matches!(self.kind.as_str(), "automation" | "mcp" | "skill") {
            return Err(invalid("请选择有效的密钥用途"));
        }
        if !(1..=90).contains(&self.ttl_days) {
            return Err(invalid("密钥有效期必须为 1–90 天"));
        }
        let allowed = role_mask(&self.role);
        let Some(scopes) = &self.scopes else {
            return Ok(allowed);
        };
        if scopes.is_empty() {
            return Err(invalid("密钥至少需要一个权限"));
        }
        let mut mask = 0;
        for scope in scopes {
            let grant = bit(scope);
            if allowed & grant == 0 || mask & grant != 0 {
                return Err(invalid("密钥权限未知、重复或超出所选角色范围"));
            }
            mask |= grant;
        }
        Ok(mask)
    }
}

pub(super) async fn list(State(auth): Shared, headers: HeaderMap) -> Output {
    let key = bearer(&headers)?;
    auth.run(move |db| {
        identify(db, &key, true)?;
        db.flush()?;
        let mut stmt = db.prepare(
            "SELECT c.id,c.label,c.role,c.created,strftime('%Y-%m-%dT%H:%M:%SZ',c.expires,'unixepoch'),
             c.owner,t.kind,t.mask,t.last_used,t.use_count
             FROM credentials c JOIN token_meta t ON t.credential=c.id
             JOIN users u ON u.name=c.owner
             WHERE c.label IS NOT NULL AND c.expires>?1 AND NOT u.disabled ORDER BY c.rowid DESC",
        )?;
        let rows = stmt.query_map([Utc::now().timestamp()], |r| {
            let role = r.get::<_,String>(2)?;
            let scopes = names(r.get::<_,u8>(7)? & role_mask(&role));
            Ok(json!({
                "id":r.get::<_,String>(0)?, "name":r.get::<_,String>(1)?,
                "role":role, "createdAt":r.get::<_,String>(3)?,
                "expiresAt":r.get::<_,String>(4)?, "owner":r.get::<_,String>(5)?,
                "kind":r.get::<_,String>(6)?, "scopes":scopes,
                "lastUsedAt":r.get::<_,Option<String>>(8)?, "useCount":r.get::<_,i64>(9)?,
            }))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Json(Value::Array(rows)))
    }).await
}

pub(super) async fn create(
    State(auth): Shared,
    headers: HeaderMap,
    Payload(input): Payload<NewKey>,
) -> Output {
    let key = bearer(&headers)?;
    auth.run(move |db| {
        let tx = db.transaction()?;
        let actor = identify(&tx, &key, true)?;
        let mask = input.validate()?;
        let now = Utc::now();
        let timestamp = now.timestamp();
        tx.execute("DELETE FROM credentials WHERE expires<=?1", [timestamp])?;
        let count = tx.query_row("SELECT count(*) FROM token_meta", [], |r| {
            r.get::<_, usize>(0)
        })?;
        if count >= MAX_KEYS {
            return Err(conflict("访问密钥已达上限，请先撤销闲置密钥"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let (token, digest) = generate("gp_t_")?;
        let expires = timestamp + i64::from(input.ttl_days) * 86400;
        tx.execute(
            "INSERT INTO credentials(id,digest,owner,label,role,created,expires)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                id,
                digest,
                actor.username,
                input.name.trim(),
                input.role,
                now.to_rfc3339_opts(SecondsFormat::Millis, true),
                expires
            ],
        )?;
        tx.execute(
            "INSERT INTO token_meta(credential,kind,mask) VALUES(?1,?2,?3)",
            params![id, input.kind, mask],
        )?;
        let detail = format!(
            "{id} · {} · {} · {}d · {}",
            input.kind,
            input.role,
            input.ttl_days,
            names(mask).join(", ")
        );
        audit(&tx, &actor.username, "token.create", &detail)?;
        tx.commit()?;
        Ok(Json(json!({"token":token,"id":id})))
    })
    .await
}

fn absent() -> Failure {
    Failure(StatusCode::NOT_FOUND, "访问密钥不存在或已过期")
}

pub(super) async fn rotate(
    State(auth): Shared,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Output {
    let key = bearer(&headers)?;
    auth.run(move |db| {
        let tx = db.transaction()?;
        let actor = identify(&tx, &key, true)?;
        let (token, digest) = generate("gp_t_")?;
        let updated = tx.execute(
            "UPDATE credentials SET digest=?1 WHERE id=?2 AND label IS NOT NULL AND expires>?3
             AND EXISTS(SELECT 1 FROM users u WHERE u.name=credentials.owner AND NOT u.disabled)",
            params![digest, id, Utc::now().timestamp()],
        )?;
        if updated != 1
            || tx.execute(
                "UPDATE token_meta SET use_count=0,last_used=NULL WHERE credential=?1",
                [&id],
            )? != 1
        {
            return Err(absent());
        }
        audit(&tx, &actor.username, "token.rotate", &id)?;
        tx.commit()?;
        Ok(Json(json!({"token":token,"id":id})))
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
            return Err(absent());
        }
        audit(&tx, &actor.username, "token.revoke", &id)?;
        tx.commit()?;
        Ok(Json(json!({"ok":true})))
    })
    .await
}
