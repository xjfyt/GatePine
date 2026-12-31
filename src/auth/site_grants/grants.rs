//! Cap the table at 64 live views. Reclaim stale entries on administrative
//! operations and retire an invalid entry on direct access. No timer, schema
//! migration or persistent key material. The audit commit precedes each table
//! mutation, while the identity store remains exclusively held.

use super::*;
use crate::runtime::Snapshot;

pub(super) struct Grant {
    id: String,
    listener_id: String,
    site: view::Projection,
    revision: u64,
    owner: String,
    session_id: String,
    created: DateTime<Utc>,
    expires: DateTime<Utc>,
    deadline: Instant,
}

fn timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn session_expiry(
    db: &Connection,
    id: &str,
    owner: &str,
    now: Clock,
) -> AuthResult<Option<DateTime<Utc>>> {
    let seconds: Option<i64> = db
        .prepare_cached(
            "SELECT c.expires FROM credentials c JOIN users u ON u.name=c.owner
             WHERE c.id=?1 AND c.owner=?2 AND c.label IS NULL AND c.expires>?3
             AND c.role='admin' AND u.role='admin' AND u.disabled=0",
        )?
        .query_row(params![id, owner, now.utc.timestamp()], |row| row.get(0))
        .optional()?;
    Ok(seconds.and_then(|value| DateTime::from_timestamp(value, 0)))
}

impl Grant {
    fn live(&self, db: &Connection, snapshot: &Snapshot, now: Clock) -> AuthResult<bool> {
        Ok(snapshot.ready
            && snapshot.revision == self.revision
            && now.utc.timestamp_millis() < self.expires.timestamp_millis()
            && now.steady < self.deadline
            && session_expiry(db, &self.session_id, &self.owner, now)?.is_some())
    }

    fn meta(&self) -> Value {
        json!({
            "id": self.id, "listenerId": self.listener_id, "host": self.site.host(),
            "createdBy": self.owner, "createdAt": timestamp(self.created),
            "expiresAt": timestamp(self.expires),
        })
    }

    fn detail(&self) -> String {
        format!("{} · {} · {}", self.id, self.listener_id, self.site.host())
    }
}

pub(super) struct Admin<'a> {
    db: &'a mut Connection,
    grants: &'a mut Grants,
    snapshot: &'a Snapshot,
    actor: Identity,
    session_expires: DateTime<Utc>,
    now: Clock,
}

impl<'a> Admin<'a> {
    pub(super) fn authorize(
        store: &'a mut usage::Store,
        key: &DigestKey,
        snapshot: &'a Snapshot,
        now: Clock,
    ) -> AuthResult<Self> {
        let (db, grants) = store.site_grants();
        let actor = identify(db, key, true)?;
        let session_expires = session_expiry(db, &actor.credential_id, &actor.username, now)?
            .ok_or_else(unauthorized)?;
        if !snapshot.ready {
            return Err(conflict("网关尚未就绪"));
        }
        Ok(Self {
            db,
            grants,
            snapshot,
            actor,
            session_expires,
            now,
        })
    }

    fn project(&self, revision: u64, listener: &str, host: &str) -> AuthResult<view::Projection> {
        if revision != self.snapshot.revision {
            return Err(conflict("已发布版本已变化，请刷新后重新预览"));
        }
        view::project(self.snapshot, listener, host)
            .ok_or_else(|| bad("请选择可授权的 HTTP 或 HTTPS 站点及精确域名"))
    }

    pub(super) fn preview(self, input: Preview) -> Output {
        let site = self.project(input.base_revision, &input.listener_id, &input.host)?;
        Ok(Json(site.present(self.now.utc)))
    }

    fn prune(&mut self) -> AuthResult<()> {
        let mut stale = Vec::new();
        for (digest, grant) in &self.grants.0 {
            if !grant.live(self.db, self.snapshot, self.now)? {
                stale.push(*digest);
            }
        }
        for digest in stale {
            self.grants.0.remove(&digest);
        }
        Ok(())
    }

    pub(super) fn list(mut self) -> Output {
        self.prune()?;
        let mut live: Vec<_> = self.grants.0.values().collect();
        live.sort_unstable_by_key(|g| std::cmp::Reverse((g.created.timestamp_millis(), &g.id)));
        let grants: Vec<_> = live.into_iter().map(Grant::meta).collect();
        Ok(Json(
            json!({"revision": self.snapshot.revision, "grants": grants}),
        ))
    }

    pub(super) fn issue(mut self, input: NewGrant) -> Output {
        if !matches!(input.ttl_minutes, 5 | 15 | 30 | 60) {
            return Err(bad("有效期可选 5、15、30 或 60 分钟"));
        }
        let site = self.project(input.base_revision, &input.listener_id, &input.host)?;
        self.prune()?;
        if self.grants.0.len() >= LIMIT {
            return Err(conflict("临时站点授权已达 64 个，请先撤销或等待到期"));
        }
        // Respect both the UTC expiry and the elapsed lifetime if the system
        // clock moves backwards. Clamp both to the current login's lifetime.
        let ttl = chrono::Duration::minutes(i64::from(input.ttl_minutes));
        let expires = (self.now.utc + ttl).min(self.session_expires);
        let deadline =
            self.now.steady + (expires - self.now.utc).to_std().map_err(|_| internal())?;
        let (token, digest) = generate(PREFIX)?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        if self.grants.0.contains_key(&digest) || self.grants.0.values().any(|g| g.id == id) {
            return Err(internal());
        }
        let grant = Grant {
            id,
            listener_id: input.listener_id,
            site,
            revision: self.snapshot.revision,
            owner: self.actor.username,
            session_id: self.actor.credential_id,
            created: self.now.utc,
            expires,
            deadline,
        };
        let tx = self.db.transaction()?;
        audit(&tx, &grant.owner, "token.site.grant", &grant.detail())?;
        tx.commit()?;
        let response = json!({
            "grant": grant.meta(), "site": grant.site.present(self.now.utc), "token": token,
        });
        self.grants.0.insert(digest, grant);
        Ok(Json(response))
    }

    pub(super) fn revoke(mut self, id: &str) -> Output {
        self.prune()?;
        let (&digest, grant) = self
            .grants
            .0
            .iter()
            .find(|(_, g)| g.id == id)
            .ok_or(Failure(StatusCode::NOT_FOUND, "未找到有效的站点授权"))?;
        let tx = self.db.transaction()?;
        audit(
            &tx,
            &self.actor.username,
            "token.site.revoke",
            &grant.detail(),
        )?;
        tx.commit()?;
        self.grants.0.remove(&digest);
        Ok(Json(json!({"ok": true})))
    }
}

pub(super) fn read(
    store: &mut usage::Store,
    digest: &DigestKey,
    snapshot: &Snapshot,
    now: Clock,
) -> Output {
    let (db, grants) = store.site_grants();
    let grant = grants.0.get(digest).ok_or_else(invalid_view)?;
    if !grant.live(db, snapshot, now)? {
        grants.0.remove(digest);
        return Err(invalid_view());
    }
    Ok(Json(json!({
        "site": grant.site.present(now.utc), "expiresAt": timestamp(grant.expires),
    })))
}
