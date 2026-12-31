//! Temporary views are separate from user sessions and management keys.
//! A single administrator session grants one exact site in one active
//! revision. Replacing the revision or ending that session ends access.
//!
//! Auth::run serializes session changes, grant updates and audit writes on
//! the existing identity store. Sample the active snapshot under that lock.
//! The in-memory table keeps only a credential digest and a bounded projection,
//! never the original credential, a runtime snapshot or its configuration.
//! Issue and preview project from the same snapshot. Guest reads address a
//! single grant and recheck its issuing session without scanning other sites.
mod grants;
#[cfg(test)]
mod tests;
mod view;

use super::*;
use crate::runtime::Runtime;
use axum::{
    body::Bytes,
    extract::{
        Path as AxumPath,
        rejection::{BytesRejection, PathRejection},
    },
    http::Uri,
};
use chrono::DateTime;
use serde::Deserialize;
use std::{collections::HashMap, time::Instant};

const PREFIX: &str = "gp_site_";
const LIMIT: usize = 64;

#[derive(Default)]
pub(super) struct Grants(HashMap<DigestKey, grants::Grant>);

#[derive(Clone, Copy)]
struct Clock {
    utc: DateTime<Utc>,
    steady: Instant,
}

impl Clock {
    fn now() -> Self {
        Self {
            utc: Utc::now(),
            steady: Instant::now(),
        }
    }
}

type Context = State<(Arc<Auth>, Arc<Runtime>)>;
type Body = Result<Bytes, BytesRejection>;

pub(crate) fn router(auth: Arc<Auth>, rt: Arc<Runtime>) -> Router {
    Router::new()
        .route("/site-grants", get(list).post(create))
        .route("/site-grants/preview", post(preview))
        .route("/site-grants/{id}", delete(revoke))
        .route("/site-status", get(status))
        .layer(DefaultBodyLimit::max(8 * 1024))
        .layer(axum::middleware::map_response(no_store))
        .with_state((auth, rt))
}

fn bad(message: &'static str) -> Failure {
    Failure(StatusCode::BAD_REQUEST, message)
}

fn no_query(uri: &Uri) -> AuthResult<()> {
    if uri.query().is_some() {
        return Err(bad("站点授权接口不接受查询参数"));
    }
    Ok(())
}

fn invalid_view() -> Failure {
    Failure(StatusCode::UNAUTHORIZED, "站点凭证无效或已失效")
}

fn lower_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn view_digest(headers: &HeaderMap) -> AuthResult<DigestKey> {
    let token = bearer_value(headers).map_err(|_| invalid_view())?;
    if !token.strip_prefix(PREFIX).is_some_and(|s| lower_hex(s, 64)) {
        return Err(invalid_view());
    }
    Ok(Sha256::digest(token).into())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Preview {
    base_revision: u64,
    listener_id: String,
    host: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NewGrant {
    base_revision: u64,
    listener_id: String,
    host: String,
    ttl_minutes: u8,
}

fn form<T: DeserializeOwned>(headers: &HeaderMap, body: Body) -> AuthResult<T> {
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"));
    let bytes = body.map_err(|_| bad("读取表单失败，请确认内容不超过 8 KiB"))?;
    // Derived structs also accept positional arrays. Preserve duplicate-field
    // detection by decoding the original bytes directly into the named type.
    if !json || !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(bad("请提交 JSON 对象"));
    }
    serde_json::from_slice(&bytes).map_err(|_| bad("请检查站点授权表单的字段与类型"))
}

async fn admin(
    State((auth, rt)): Context,
    headers: HeaderMap,
    uri: Uri,
    action: impl FnOnce(grants::Admin<'_>) -> Output + Send + 'static,
) -> Output {
    let key = bearer(&headers)?;
    auth.run(move |store| {
        let snapshot = rt.snapshot();
        let admin = grants::Admin::authorize(store, &key, &snapshot, Clock::now())?;
        no_query(&uri)?;
        action(admin)
    })
    .await
}

async fn list(state: Context, headers: HeaderMap, uri: Uri) -> Output {
    admin(state, headers, uri, |admin| admin.list()).await
}

async fn preview(state: Context, headers: HeaderMap, uri: Uri, body: Body) -> Output {
    let input = form(&headers, body);
    admin(state, headers, uri, move |admin| admin.preview(input?)).await
}

async fn create(state: Context, headers: HeaderMap, uri: Uri, body: Body) -> Output {
    let input = form(&headers, body);
    admin(state, headers, uri, move |admin| admin.issue(input?)).await
}

async fn revoke(
    state: Context,
    headers: HeaderMap,
    uri: Uri,
    id: Result<AxumPath<String>, PathRejection>,
) -> Output {
    let id = id.ok().map(|path| path.0);
    admin(state, headers, uri, move |admin| {
        let id = id
            .filter(|id| lower_hex(id, 32))
            .ok_or_else(|| bad("站点授权标识无效"))?;
        admin.revoke(&id)
    })
    .await
}

async fn status(State((auth, rt)): Context, headers: HeaderMap, uri: Uri) -> Output {
    let digest = view_digest(&headers)?;
    auth.run(move |store| {
        let result = grants::read(store, &digest, &rt.snapshot(), Clock::now())?;
        no_query(&uri)?;
        Ok(result)
    })
    .await
}
