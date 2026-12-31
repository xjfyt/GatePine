use axum::{
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
include!(concat!(env!("OUT_DIR"), "/assets.rs"));
pub async fn render(uri: Uri) -> Response {
    let file = uri.path().trim_start_matches('/');
    let file = if file.is_empty() || !file.contains('.') {
        "index.html"
    } else {
        file
    };
    if let Some(bytes) = asset(file) {
        let mime = mime_guess::from_path(file).first_or_octet_stream();
        ([(header::CONTENT_TYPE, mime.to_string())], bytes).into_response()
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
