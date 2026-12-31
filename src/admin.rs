//! Administrative HTTP surface. Authentication precedes request body extraction.
mod audit_page;

use crate::{
    auth::{self, Auth, Identity},
    history::{DuplicateOperation, OperationId, Receipt},
    metrics::hourly,
    model::Config,
    routing,
    runtime::{Candidate, Runtime},
    tls,
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State, rejection::QueryRejection},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type Shared = State<Arc<Runtime>>;
type Output = Result<Json<Value>, Error>;
struct Error(StatusCode, String);
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        let status = if e.is::<crate::history::Conflict>()
            || e.is::<DuplicateOperation>()
            || e.to_string().contains("版本已更新")
        {
            StatusCode::CONFLICT
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        };
        Self(status, format!("{e:#}"))
    }
}
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| Error(StatusCode::INTERNAL_SERVER_ERROR, "后台任务中断".to_owned()))?
        .map_err(Into::into)
}
fn denied() -> Error {
    Error(StatusCode::FORBIDDEN, "没有此操作权限".into())
}
fn writable(id: &Identity) -> Result<(), Error> {
    if id.role == "viewer" {
        Err(denied())
    } else {
        Ok(())
    }
}
async fn protected(
    State((auth, scope)): State<(Arc<Auth>, &'static str)>,
    mut req: Request,
    next: Next,
) -> Response {
    let identity = match auth.authenticate(req.headers()).await {
        Ok(identity) => identity,
        Err(res) => return res,
    };
    if !identity.permits(scope) {
        return denied().into_response();
    }
    req.extensions_mut().insert(Arc::new(identity));
    next.run(req).await
}
async fn config(State(rt): Shared) -> Json<Value> {
    let s = rt.snapshot();
    Json(json!({"revision":s.revision,"config":s.config.as_ref(),"ready":s.ready}))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Change {
    base_revision: u64,
    config: Config,
    #[serde(default)]
    reason: String,
    #[serde(default, deserialize_with = "OperationId::present")]
    operation_id: Option<OperationId>,
}
async fn preview(State(rt): Shared, Json(input): Json<Change>) -> Output {
    if input.operation_id.is_some() {
        return Err(Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "预览不接受 operationId".into(),
        ));
    }
    let result = rt
        .preview(input.base_revision, input.config.clone())
        .await?;
    Ok(Json(
        json!({"changes":result.changes,"warnings":result.warnings,"trustedProxyChanges":result.trusted_proxy_changes,"config":input.config}),
    ))
}
async fn simulate(Json(input): Json<Value>) -> Output {
    blocking(move || routing::simulate(input)).await.map(Json)
}
async fn compare(State(rt): Shared, Json(input): Json<Value>) -> Output {
    // Retain only the configuration, not active pools, credentials or TLS keys.
    let (revision, config) = {
        let current = rt.snapshot();
        if !current.ready {
            return Err(Error(
                StatusCode::CONFLICT,
                "当前版本尚未激活，请先单独试算候选配置".into(),
            ));
        }
        (current.revision, current.config.clone())
    };
    let report = blocking(move || routing::compare(input, revision, &config)).await?;
    let current = rt.snapshot().revision;
    if current != revision {
        return Err(anyhow::Error::new(crate::history::Conflict {
            base: revision,
            current,
        })
        .into());
    }
    Ok(Json(report))
}
async fn publish(
    State(rt): Shared,
    Extension(id): Extension<Arc<Identity>>,
    Json(input): Json<Change>,
) -> Output {
    writable(&id)?;
    let (revision, cfg) = rt
        .publish(
            input.base_revision,
            Candidate::New(Box::new(input.config)),
            id.username.clone(),
            input.reason,
            input.operation_id,
        )
        .await?;
    Ok(Json(
        json!({"revision":revision,"config":cfg.as_ref(),"ready":true}),
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Restore {
    base_revision: u64,
    revision: u64,
    reason: String,
    #[serde(default, deserialize_with = "OperationId::present")]
    operation_id: Option<OperationId>,
}
async fn rollback(
    State(rt): Shared,
    Extension(id): Extension<Arc<Identity>>,
    Json(input): Json<Restore>,
) -> Output {
    writable(&id)?;
    let (revision, cfg) = rt
        .publish(
            input.base_revision,
            Candidate::Restore(input.revision),
            id.username.clone(),
            input.reason,
            input.operation_id,
        )
        .await?;
    Ok(Json(
        json!({"revision":revision,"config":cfg.as_ref(),"ready":true}),
    ))
}
async fn operation(
    State(rt): Shared,
    Extension(id): Extension<Arc<Identity>>,
    Path(operation): Path<String>,
) -> Output {
    writable(&id)?;
    let key = OperationId::parse(operation)?;
    let db = rt.history.clone();
    let result = blocking(move || db.receipt(&id.username, &key)).await?;
    // The SQLite transaction commits immediately before the snapshot swap.
    // Never confirm the new version while the runtime still serves the old one.
    let active = rt.snapshot();
    let status = match result {
        Receipt::Missing => "unknown",
        Receipt::Failed => "failed",
        Receipt::Pending => "pending",
        Receipt::Committed(n) if n > active.revision => "pending",
        Receipt::Committed(n) if n < active.revision => "superseded",
        Receipt::Committed(_) if !active.ready => "unknown",
        Receipt::Committed(_) => "applied",
    };
    let mut result_json = json!({"status":status,"currentRevision":active.revision});
    if let Receipt::Committed(n) = result
        && matches!(status, "applied" | "superseded")
    {
        result_json["revision"] = json!(n);
    }
    Ok(Json(result_json))
}
async fn revisions(State(rt): Shared) -> Output {
    blocking(move || rt.history.list()).await.map(Json)
}
async fn revision(State(rt): Shared, Path(number): Path<u64>) -> Output {
    let cfg = blocking(move || rt.history.load(number)).await?;
    Ok(Json(json!({"revision":number,"config":cfg})))
}
async fn audit(State(rt): Shared, Extension(auth): Extension<Arc<Auth>>) -> Output {
    let mut events = blocking(move || {
        let mut entries = rt.history.recent_audit()?;
        entries.extend(auth.recent_audit()?);
        Ok(entries)
    })
    .await?;
    events.sort_by(|a, b| b["createdAt"].as_str().cmp(&a["createdAt"].as_str()));
    events.truncate(300);
    Ok(Json(Value::Array(events)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HourlyQuery {
    hours: Option<u16>,
}
async fn history_metrics(
    Extension(reader): Extension<hourly::Reader>,
    query: Result<Query<HourlyQuery>, QueryRejection>,
) -> Result<Json<hourly::Report>, Error> {
    let invalid = || {
        Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "hours 应为 1 至 744 的整数".into(),
        )
    };
    let hours = query.map_err(|_| invalid())?.hours.unwrap_or(24);
    if !(1..=hourly::MAX_HOURS).contains(&hours) {
        return Err(invalid());
    }
    Ok(Json(reader.report(hours)))
}
async fn metrics(State(rt): Shared, Extension(reader): Extension<hourly::Reader>) -> Json<Value> {
    let mut view = rt.metrics.snapshot();
    if let Some(status) = reader.status() {
        view["hourly"] = json!(status);
    }
    if let Some(llm) = rt.llm.snapshot() {
        view["llm"] = llm;
    }
    let snapshot = rt.snapshot();
    if let Some(aggregate) = rt.aggregate.snapshot(&snapshot.config) {
        view["aggregate"] = aggregate;
    }
    if let Some(ai) = rt.ai.snapshot(&snapshot.config) {
        view["ai"] = ai;
    }
    let (active, limit) = rt.connections();
    view["connections"] = json!({"active":active,"limit":limit});
    view["upstreamPools"] = rt.client.pool_stats();
    view["health"] = rt.pool.health(&snapshot.config, &snapshot.index);
    view["revision"] = json!(snapshot.revision);
    if let Some(plugins) = rt.plugins.metrics() {
        view["plugins"] = plugins;
    }
    view["serviceLimits"] = rt.pool.service_limits(&snapshot.config);
    view["consumers"] = rt.policies.consumer_metrics(&snapshot.config);
    view["ready"] = json!(snapshot.ready);
    Json(view)
}
async fn plugin_metrics(State(rt): Shared) -> Json<crate::plugins::Snapshot> {
    let snapshot = rt.snapshot();
    // Failed restore keeps unvalidated configuration for repair. Only a
    // ready snapshot can supply trusted, bounded plugin IDs to metrics.
    let active = snapshot.ready.then_some(snapshot.config.as_ref());
    Json(rt.plugins.observations(snapshot.revision, active))
}
async fn prometheus(State(rt): Shared) -> Result<impl IntoResponse, Error> {
    // Limit concurrent snapshot construction, including jobs whose clients
    // disconnect while spawn_blocking is still rendering the text.
    static RENDERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let permit = RENDERS
        .acquire()
        .await
        .expect("scrape gate is never closed");
    let body = blocking(move || {
        let _permit = permit;
        Ok(rt.prometheus())
    })
    .await?;
    Ok((
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    ))
}
async fn certificates(State(rt): Shared) -> Output {
    blocking(move || {
        let snapshot = rt.snapshot();
        let mut certs = tls::info(&rt.certs, &snapshot.config)?;
        if let Some(rows) = certs.as_array_mut() {
            for row in rows {
                row["revision"] = json!(snapshot.revision);
            }
        }
        Ok(certs)
    })
    .await
    .map(Json)
}
async fn import(
    State(rt): Shared,
    Extension(id): Extension<Arc<Identity>>,
    Json(body): Json<Value>,
) -> Output {
    if id.role != "admin" {
        return Err(denied());
    }
    let cert = blocking(move || {
        let cert = tls::import(&rt.certs, body)?;
        rt.history
            .event(&id.username, "certificate.import", &cert.id)?;
        Ok(cert)
    })
    .await?;
    Ok(Json(json!(cert)))
}
pub fn router(rt: Arc<Runtime>, auth: Arc<Auth>, hourly: hourly::Reader) -> Router {
    // Associate each handler with its permission at registration. Authorization
    // runs before extraction, without a second parser for nested request paths.
    let scoped = |scope: &'static str, handlers: Router<Arc<Runtime>>| {
        handlers.route_layer(middleware::from_fn_with_state(
            (auth.clone(), scope),
            protected,
        ))
    };
    let routes = scoped(
        "config:read",
        Router::new()
            .route("/config", get(config))
            .route("/simulate", post(simulate))
            .route("/simulate/compare", post(compare))
            .route("/preview", post(preview))
            .route("/revisions", get(revisions))
            .route("/revisions/{revision}", get(revision))
            .route("/certificates", get(certificates)),
    )
    .merge(scoped(
        "config:write",
        Router::new()
            .route("/operations/{operationId}", get(operation))
            .route("/publish", post(publish))
            .route("/rollback", post(rollback)),
    ))
    .merge(scoped(
        "metrics:read",
        Router::new()
            .route("/metrics", get(metrics))
            .route("/metrics/hourly", get(history_metrics))
            .layer(Extension(hourly))
            .route("/metrics/plugins", get(plugin_metrics))
            .route("/metrics/prometheus", get(prometheus)),
    ))
    .merge(scoped(
        "audit:read",
        Router::new()
            .route("/audit", get(audit))
            .route("/audit/page", get(audit_page::page))
            .layer(Extension(Arc::new(audit_page::Pages::new()))),
    ))
    .merge(scoped(
        "certificates:write",
        Router::new().route("/certificates/import", post(import)),
    ))
    .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
    .layer(Extension(auth.clone()))
    .with_state(rt.clone())
    .merge(auth::site_grants::router(auth.clone(), rt.clone()))
    .merge(auth::router(auth))
    .fallback(|| async { Error(StatusCode::NOT_FOUND, "未知管理接口".into()) });
    Router::new()
        .nest("/admin/v1", routes)
        .route(
            "/healthz",
            get(move || async move {
                if rt.snapshot().ready {
                    StatusCode::OK
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                }
            }),
        )
        .fallback(get(crate::console::render))
        .layer(middleware::map_response(security_headers))
}
async fn security_headers(mut response: Response) -> Response {
    let immutable = response
        .extensions()
        .get::<crate::console::VersionedAsset>()
        .is_some();
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if immutable {
            "private, max-age=31536000, immutable"
        } else {
            "no-store"
        }),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static("default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; base-uri 'none'; frame-ancestors 'none'; object-src 'none'"));
    headers.insert(
        "x-request-id",
        HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()).unwrap(),
    );
    response
}
