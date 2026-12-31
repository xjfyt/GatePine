use axum::{
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
include!(concat!(env!("OUT_DIR"), "/assets.rs"));
/// Only a successful embedded asset response can carry this marker. HTML,
/// APIs and failed lookups always use the admin router's no-store policy.
#[derive(Clone, Copy)]
pub(crate) struct VersionedAsset;

fn versioned(file: &str) -> bool {
    let Some(stem) = file
        .strip_prefix("assets/")
        .and_then(|n| n.strip_suffix(".js").or_else(|| n.strip_suffix(".css")))
    else {
        return false;
    };
    let (prefix, hash) = stem.as_bytes().split_at(stem.len().saturating_sub(8));
    prefix.len() > 1
        && prefix.ends_with(b"-")
        && !prefix.contains(&b'/')
        && hash
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub async fn render(uri: Uri) -> Response {
    let file = uri.path().trim_start_matches('/');
    let file = if file.is_empty() || !file.contains('.') {
        "index.html"
    } else {
        file
    };
    if let Some(bytes) = asset(file) {
        let mime = mime_guess::from_path(file).first_or_octet_stream();
        let mut response = ([(header::CONTENT_TYPE, mime.to_string())], bytes).into_response();
        if versioned(file) {
            response.extensions_mut().insert(VersionedAsset);
        }
        response
    } else if file == "index.html" {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "尚未构建控制台。先运行 npm --prefix web ci 和 npm run web:build，再编译 Rust 程序。",
        )
            .into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_named_fingerprinted_vite_chunks_are_cacheable() {
        for name in ["assets/index-5fDf6_1-.js", "assets/AiGateway-d8Q-10_9.css"] {
            assert!(versioned(name));
        }
        for name in [
            "index.html",
            "assets/common.js",
            "assets/foo/bar-abcd1234.css",
            "assets/x-abc.js",
            "admin/v1/demo.js",
            "assets/demo-abcd1234.html",
            "assets/x-你好ab.css",
        ] {
            assert!(!versioned(name));
        }
    }
}
