//! Server-side OIDC authorization code flow. The console only sees a fixed
//! fragment and exchanges an HttpOnly one-use ticket for its local session.
mod provider;
mod state;

pub(crate) use provider::Provider;

use crate::auth::Auth;
use axum::{
    Json, Router,
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use state::{FLOW_TTL, TICKET_TTL};
use std::{sync::Arc, time::Duration};

const FLOW: &str = "gp_oidc_flow";
const TICKET: &str = "gp_oidc_ticket";

pub(crate) fn router(auth: Arc<Auth>) -> Router {
    Router::new()
        .route("/oidc/login", get(login))
        .route("/oidc/callback", get(callback))
        .route("/oidc/exchange", post(exchange))
        .with_state(auth)
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

fn disabled() -> Response {
    error(StatusCode::NOT_FOUND, "单点登录未启用")
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .filter_map(|(k, v)| (k == name).then_some(v));
    let value = values.next()?;
    (values.next().is_none() && value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit()))
        .then_some(value)
}

impl Provider {
    fn set_cookie(&self, response: &mut Response, name: &str, key: &str, ttl: Duration) {
        let same_site = if name == FLOW { "Lax" } else { "Strict" };
        let secure = if self.origin.starts_with("https://") {
            "; Secure"
        } else {
            ""
        };
        let cookie = format!(
            "{name}={key}; HttpOnly; SameSite={same_site}; Path=/admin/v1/oidc; Max-Age={}{secure}",
            ttl.as_secs()
        );
        response.headers_mut().append(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).expect("static cookie attributes and hex value"),
        );
    }
}

async fn login(State(auth): State<Arc<Auth>>) -> Response {
    let Some(provider) = &auth.oidc else {
        return disabled();
    };
    let Some((url, key)) = provider.start().await else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "单点登录暂时不可用");
    };
    let mut response = Redirect::to(url.as_str()).into_response();
    provider.set_cookie(&mut response, FLOW, &key, FLOW_TTL);
    response
}

#[derive(Deserialize)]
struct Callback {
    state: String,
    code: Option<String>,
    error: Option<String>,
    iss: Option<String>,
}

async fn callback(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    query: Result<Query<Callback>, QueryRejection>,
) -> Response {
    let Some(provider) = &auth.oidc else {
        return disabled();
    };
    let ticket = async {
        let Query(params) = query.ok()?;
        let key = cookie(&headers, FLOW)?;
        let flow = provider
            .flows
            .consume(key, |flow| flow.matches(&params.state))?;
        if params.error.is_some() || params.iss.is_some_and(|iss| iss != provider.issuer) {
            return None;
        }
        let code = params.code.filter(|v| !v.is_empty() && v.len() <= 8192)?;
        provider.verify(flow, code).await
    }
    .await;
    let mut response = if let Some(value) = ticket {
        let mut response = Redirect::to("/#oidc").into_response();
        provider.set_cookie(&mut response, TICKET, &value, TICKET_TTL);
        response
    } else {
        let mut response = Redirect::to("/#oidc-error").into_response();
        provider.set_cookie(&mut response, TICKET, "", Duration::ZERO);
        response
    };
    provider.set_cookie(&mut response, FLOW, "", Duration::ZERO);
    response
}

async fn exchange(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> Response {
    let Some(provider) = &auth.oidc else {
        return disabled();
    };
    let mut origins = headers.get_all(header::ORIGIN).iter();
    if origins.next().and_then(|v| v.to_str().ok()) != Some(&provider.origin)
        || origins.next().is_some()
    {
        return error(StatusCode::FORBIDDEN, "单点登录来源不匹配");
    }
    let subject = cookie(&headers, TICKET).and_then(|key| provider.tickets.consume(key, |_| true));
    let mut response = if let Some(subject) = subject {
        auth.finish_oidc(provider.issuer.clone(), subject)
            .await
            .into_response()
    } else {
        error(StatusCode::UNAUTHORIZED, "单点登录已失效，请重试")
    };
    provider.set_cookie(&mut response, TICKET, "", Duration::ZERO);
    response
}

#[cfg(test)]
mod tests;
