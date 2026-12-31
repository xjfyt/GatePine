//! Read-only static sites. Keep the descriptor selected during path traversal
//! through to the end of the response, including range and conditional reads.
use crate::model::Route;
use axum::{extract::Request, response::Response};
use std::path::Path;

#[cfg(unix)]
mod negotiate;
#[cfg(unix)]
mod site;
#[cfg(all(test, unix))]
mod tests;
#[cfg(unix)]
mod transfer;

#[cfg(unix)]
pub fn check(root: &Path, mount: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    site::open_dir(root, mount)
        .map(drop)
        .context("静态挂载必须是站点根目录内可读的相对目录，不允许隐藏目录或符号链接")
}

#[cfg(unix)]
pub async fn serve(root: &Path, route: &Route, req: Request) -> Response {
    use axum::{
        http::{Method, StatusCode, header},
        response::IntoResponse,
    };
    let head = req.method() == Method::HEAD;
    if !head && req.method() != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
        )
            .into_response();
    }
    // A single HTTP/2 connection can carry many concurrent downloads.
    // Bound blocking jobs and hold each slot until its response is dropped.
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(512);
    let Ok(slot) = SLOTS.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let (parts, _) = req.into_parts();
    let root = root.to_owned();
    let mount = route.mount.clone();
    let spa = route.spa;
    let exact = route.exact_path;
    // File opens, metadata, and seeks are blocking even when used from Tokio.
    let result = tokio::task::spawn_blocking(move || {
        let asset = site::resolve(&root, &mount, parts.uri.path(), &parts.headers, spa)?;
        if asset.directory_index && !exact {
            let external = parts
                .extensions
                .get::<axum::extract::OriginalUri>()
                .map_or(&parts.uri, |original| &original.0);
            if !external.path().ends_with('/') {
                // After appending "/" the relative path will be as long as today's
                // absolute path. Do not redirect to a path the lookup would reject.
                if parts.uri.path().len() > site::MAX_RELATIVE_PATH {
                    return Err(StatusCode::URI_TOO_LONG);
                }
                // Only emit an origin-relative location. Never copy a URI authority or Host.
                let mut location = format!("{}/", external.path());
                crate::routing::normalize_path(&location).map_err(|_| StatusCode::BAD_REQUEST)?;
                if let Some(query) = external.query() {
                    location.push('?');
                    location.push_str(query);
                }
                let value = header::HeaderValue::from_str(&location)
                    .map_err(|_| StatusCode::BAD_REQUEST)?;
                return Ok(
                    (StatusCode::PERMANENT_REDIRECT, [(header::LOCATION, value)]).into_response(),
                );
            }
        }
        transfer::respond(asset, &parts.headers, head, slot)
    })
    .await;
    let mut response = match result {
        Ok(Ok(resp)) => resp,
        Ok(Err(status)) => status.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    response.headers_mut().insert(
        header::VARY,
        if spa {
            header::HeaderValue::from_static("Accept-Encoding, Accept")
        } else {
            header::HeaderValue::from_static("Accept-Encoding")
        },
    );
    response
}

// Never silently fall back to path-based, racy filesystem access.
#[cfg(not(unix))]
pub fn check(_: &Path, _: &str) -> anyhow::Result<()> {
    anyhow::bail!("当前平台不支持安全静态挂载")
}

#[cfg(not(unix))]
pub async fn serve(_: &Path, _: &Route, _: Request) -> Response {
    use axum::response::IntoResponse;
    axum::http::StatusCode::NOT_IMPLEMENTED.into_response()
}
