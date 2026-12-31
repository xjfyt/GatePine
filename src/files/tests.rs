use super::{check, serve};
use crate::model::Route;
use axum::{
    body::{Body, Bytes, to_bytes},
    http::{Request, Response, StatusCode, header},
};
use std::{fs, os::unix::fs::symlink};
use tempfile::{TempDir, tempdir};

struct Site {
    root: TempDir,
    route: Route,
}

impl Site {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let dir = root.path().join("portal");
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join("index.html"), "home").unwrap();
        fs::write(dir.join("docs/index.html"), "guide").unwrap();
        fs::write(dir.join("sample.txt"), "0123456789").unwrap();
        Self {
            root,
            route: Route {
                action: "static".into(),
                mount: "portal".into(),
                path_prefix: "/".into(),
                ..Default::default()
            },
        }
    }

    async fn request(&self, method: &str, uri: &str, headers: &[(&str, &str)]) -> Response<Bytes> {
        let mut builder = Request::builder().method(method).uri(uri);
        for &(key, value) in headers {
            builder = builder.header(key, value);
        }
        let request = builder.body(Body::empty()).unwrap();
        let response = serve(self.root.path(), &self.route, request).await;
        let (parts, body) = response.into_parts();
        Response::from_parts(parts, to_bytes(body, 4096).await.unwrap())
    }
}

#[tokio::test]
async fn directory_index_resolves_relative_to_mount() {
    let site = Site::new();
    assert!(check(site.root.path(), "portal").is_ok());
    for (path, body) in [("/", "home"), ("/docs/?lang=zh", "guide")] {
        let response = site.request("GET", path, &[]).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.body().as_ref(), body.as_bytes());
        assert!(
            response.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
    }
}

#[tokio::test]
async fn directory_index_redirects_get_and_head_before_range_or_validator_checks() {
    let site = Site::new();
    for method in ["GET", "HEAD"] {
        let response = site
            .request(
                method,
                "/docs?locale=zh&next=%2Fguide&next=2",
                &[("if-none-match", "*"), ("range", "bytes=0-1")],
            )
            .await;
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            response.headers()[header::LOCATION],
            "/docs/?locale=zh&next=%2Fguide&next=2"
        );
        assert!(response.body().is_empty());
    }
    for uri in ["/docs/", "/docs/index.html", "/sample.txt"] {
        let response = site.request("GET", uri, &[]).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::LOCATION));
    }
    let absolute = site
        .request("GET", "https://portal.example/docs?next=//example.org", &[])
        .await;
    assert_eq!(
        absolute.headers()[header::LOCATION],
        "/docs/?next=//example.org"
    );
}

#[tokio::test]
async fn only_resolved_indexes_on_prefix_routes_get_a_directory_redirect() {
    let mut site = Site::new();
    let dir = site.root.path().join("portal");
    fs::create_dir(dir.join("empty")).unwrap();
    symlink("docs", dir.join("alias")).unwrap();
    for path in ["/empty", "/alias", "/missing.js", "/sample.txt/"] {
        let response = site.request("GET", path, &[]).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(!response.headers().contains_key(header::LOCATION));
    }
    site.route.spa = true;
    let html = [("accept", "text/html")];
    let fallback = site.request("GET", "/empty", &html).await;
    assert_eq!(fallback.body().as_ref(), b"home");
    assert!(!fallback.headers().contains_key(header::LOCATION));
    // An exact route would no longer match after adding a slash.
    site.route.path_prefix = "/docs".into();
    site.route.exact_path = true;
    let exact = site.request("GET", "/docs", &html).await;
    assert_eq!(exact.body().as_ref(), b"guide");
    assert!(!exact.headers().contains_key(header::LOCATION));
}

#[tokio::test]
async fn spa_fallback_requires_opt_in_html_navigation_and_extensionless_path() {
    let mut site = Site::new();
    let html = [("accept", "text/html")];
    let disabled = site.request("GET", "/orders/7", &html).await;
    assert_eq!(disabled.status(), StatusCode::NOT_FOUND);

    site.route.spa = true;
    for (path, accept) in [
        ("/orders/7", "application/json"),
        ("/orders/7", "*/*"),
        ("/missing.js", "text/html"),
    ] {
        let response = site.request("GET", path, &[("accept", accept)]).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}: {accept}");
    }
    let page = site.request("GET", "/orders/7", &html).await;
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(page.body().as_ref(), b"home");
    let head = site.request("HEAD", "/orders/7", &html).await;
    assert_eq!(head.status(), StatusCode::OK);
    assert!(head.body().is_empty());
    let post = site.request("POST", "/orders/7", &html).await;
    assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn head_matches_get_metadata_without_a_body() {
    let site = Site::new();
    let get = site.request("GET", "/sample.txt", &[]).await;
    let head = site.request("HEAD", "/sample.txt", &[]).await;
    assert_eq!(get.status(), StatusCode::OK);
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(get.body().as_ref(), b"0123456789");
    assert!(head.body().is_empty());
    assert_eq!(head.headers()[header::CONTENT_LENGTH], "10");
    for key in ["etag", "last-modified", "content-type", "content-length"] {
        assert_eq!(head.headers()[key], get.headers()[key], "{key}");
    }
}

#[tokio::test]
async fn validators_avoid_resending_unchanged_file() {
    let site = Site::new();
    let get = site.request("GET", "/sample.txt", &[]).await;
    for (validator, condition) in [
        ("etag", "if-none-match"),
        ("last-modified", "if-modified-since"),
    ] {
        let value = get.headers()[validator].to_str().unwrap();
        let cached = site
            .request("GET", "/sample.txt", &[(condition, value)])
            .await;
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED, "{condition}");
        assert!(cached.body().is_empty());
    }
}

#[tokio::test]
async fn ranges_include_both_endpoints_and_report_unsatisfiable_length() {
    let site = Site::new();
    for (range, expected, bytes) in [
        ("bytes=3-5", "bytes 3-5/10", "345"),
        ("bytes=-3", "bytes 7-9/10", "789"),
        ("bytes=6-", "bytes 6-9/10", "6789"),
    ] {
        let part = site
            .request("GET", "/sample.txt", &[("range", range)])
            .await;
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(part.headers()[header::CONTENT_RANGE], expected);
        assert_eq!(part.body().as_ref(), bytes.as_bytes());
    }
    let invalid = site
        .request("GET", "/sample.txt", &[("range", "bytes=10-")])
        .await;
    assert_eq!(invalid.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(invalid.headers()[header::CONTENT_RANGE], "bytes */10");
}

#[tokio::test]
async fn precompressed_siblings_are_negotiated_without_changing_media_type() {
    let site = Site::new();
    let portal = site.root.path().join("portal");
    // Distinct byte markers verify which file is streamed without a codec dependency.
    fs::write(portal.join("sample.txt.br"), "brotli").unwrap();
    fs::write(portal.join("sample.txt.gz"), "gzip").unwrap();
    let plain = site.request("GET", "/sample.txt", &[]).await;
    assert_eq!(plain.body().as_ref(), b"0123456789");
    assert!(!plain.headers().contains_key(header::CONTENT_ENCODING));
    for (encoding, marker) in [("br", "brotli"), ("gzip", "gzip")] {
        let accept = [("accept-encoding", encoding)];
        let get = site.request("GET", "/sample.txt", &accept).await;
        assert_eq!(get.status(), StatusCode::OK);
        assert_eq!(get.headers()[header::CONTENT_ENCODING], encoding);
        assert_eq!(
            get.headers()[header::CONTENT_TYPE],
            plain.headers()[header::CONTENT_TYPE]
        );
        assert!(
            get.headers()[header::VARY]
                .to_str()
                .unwrap()
                .to_ascii_lowercase()
                .contains("accept-encoding")
        );
        assert_eq!(get.body().as_ref(), marker.as_bytes());
        let head = site.request("HEAD", "/sample.txt", &accept).await;
        assert_eq!(head.headers()[header::CONTENT_ENCODING], encoding);
        assert_eq!(
            head.headers()[header::CONTENT_LENGTH],
            get.headers()[header::CONTENT_LENGTH]
        );
        assert!(head.body().is_empty());
    }
}

#[test]
fn mount_must_be_a_real_relative_directory() {
    let site = Site::new();
    let root = site.root.path();
    symlink("portal", root.join("alias")).unwrap();
    for name in ["", "..", "missing", "portal/sample.txt", "alias"] {
        assert!(check(root, name).is_err(), "unexpected mount {name:?}");
    }
    assert!(check(root, root.join("portal").to_str().unwrap()).is_err());
}

#[tokio::test]
async fn hidden_files_and_symbolic_links_are_not_served() {
    let site = Site::new();
    let dir = site.root.path().join("portal");
    fs::write(dir.join(".hidden"), "hidden").unwrap();
    symlink("sample.txt", dir.join("alias.txt")).unwrap();
    symlink("docs", dir.join("linked")).unwrap();
    for path in ["/.hidden", "/alias.txt", "/linked/index.html"] {
        let response = site.request("GET", path, &[]).await;
        assert!(!response.status().is_success(), "{path}");
    }
}

#[tokio::test]
async fn range_only_applies_to_get_and_requires_a_strong_if_range_validator() {
    let site = Site::new();
    let head = site
        .request("HEAD", "/sample.txt", &[("range", "bytes=0-2")])
        .await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()[header::CONTENT_LENGTH], "10");
    assert!(!head.headers().contains_key(header::CONTENT_RANGE));
    let etag = head.headers()[header::ETAG].to_str().unwrap();
    let weak_tag = format!("W/{}", etag.trim_start_matches("W/"));
    let get = site
        .request(
            "GET",
            "/sample.txt",
            &[("range", "bytes=0-2"), ("if-range", &weak_tag)],
        )
        .await;
    assert_eq!(get.status(), StatusCode::OK);
    assert_eq!(get.body().as_ref(), b"0123456789");
}

#[tokio::test]
async fn etag_condition_takes_precedence_over_last_modified() {
    let site = Site::new();
    let head = site.request("HEAD", "/sample.txt", &[]).await;
    let modified = head.headers()[header::LAST_MODIFIED].to_str().unwrap();
    let get = site
        .request(
            "GET",
            "/sample.txt",
            &[
                ("if-none-match", r#""different""#),
                ("if-modified-since", modified),
            ],
        )
        .await;
    assert_eq!(get.status(), StatusCode::OK);
    assert_eq!(get.body().as_ref(), b"0123456789");
}

#[tokio::test]
async fn stale_compressed_file_is_skipped_and_identity_can_be_refused() {
    let site = Site::new();
    let variant = site.root.path().join("portal/sample.txt.gz");
    let gzip = fs::File::create(variant).unwrap();
    gzip.set_modified(std::time::UNIX_EPOCH).unwrap();
    let req = |value| [("accept-encoding", value)];
    let response = site.request("GET", "/sample.txt", &req("gzip")).await;
    assert_eq!(response.body().as_ref(), b"0123456789");
    let excluded = site
        .request("GET", "/sample.txt", &req("gzip, identity;q=0"))
        .await;
    assert_eq!(excluded.status(), StatusCode::NOT_ACCEPTABLE);
}

#[tokio::test]
async fn download_streams_from_the_open_file_after_atomic_site_update() {
    use futures_util::StreamExt;
    let site = Site::new();
    let dir = site.root.path().join("portal");
    let original = dir.join("download.bin");
    fs::write(&original, vec![b'X'; 128 * 1024]).unwrap();
    let request = Request::builder()
        .uri("/download.bin")
        .body(Body::empty())
        .unwrap();
    let response = serve(site.root.path(), &site.route, request).await;
    fs::rename(&original, dir.join("previous.bin")).unwrap();
    fs::write(&original, b"new content").unwrap();
    let mut data = response.into_body().into_data_stream();
    let first = data.next().await.unwrap().unwrap();
    assert!(!first.is_empty() && first.len() <= 32 * 1024);
    assert!(first.iter().all(|b| *b == b'X'));
    drop(data);
    let new = site.request("GET", "/download.bin", &[]).await;
    assert_eq!(new.body().as_ref(), b"new content");
}

#[tokio::test]
async fn final_static_frame_closes_exactly_without_an_eof_poll() {
    use http_body::Body as _;
    use http_body_util::BodyExt;

    let site = Site::new();
    let path = site.root.path().join("portal/frame.bin");
    for count in [0, 1, 16384, 16385, 32768, 65537, 128 * 1024] {
        fs::write(&path, vec![b'a'; count]).unwrap();
        let req = Request::builder()
            .uri("/frame.bin")
            .body(Body::empty())
            .unwrap();
        let mut body = serve(site.root.path(), &site.route, req).await.into_body();
        let mut remaining = count;
        loop {
            assert_eq!(body.size_hint().exact(), Some(remaining as u64));
            assert_eq!(body.is_end_stream(), remaining == 0);
            if remaining == 0 {
                break;
            }
            let frame = body.frame().await.unwrap().unwrap();
            let chunk = frame.data_ref().unwrap();
            assert!(!chunk.is_empty() && chunk.len() <= 32 * 1024);
            remaining -= chunk.len();
        }
        assert!(body.frame().await.is_none());
    }
}

#[tokio::test]
async fn a_short_read_is_an_error_not_a_complete_transfer() {
    use http_body::Body as _;
    use http_body_util::BodyExt;

    let site = Site::new();
    let path = site.root.path().join("portal/short.bin");
    fs::write(&path, vec![b'a'; 128 * 1024]).unwrap();
    let req = Request::builder()
        .uri("/short.bin")
        .body(Body::empty())
        .unwrap();
    let mut body = serve(site.root.path(), &site.route, req).await.into_body();
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(512)
        .unwrap();
    assert_eq!(
        body.frame()
            .await
            .unwrap()
            .unwrap()
            .data_ref()
            .unwrap()
            .len(),
        512
    );
    assert!(!body.is_end_stream());
    assert!(body.frame().await.unwrap().is_err());
    assert!(body.frame().await.is_none());
}
