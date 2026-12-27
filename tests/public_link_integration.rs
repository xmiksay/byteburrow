//! Public share links `GET /s/{token}/[{*path}]` (ADR 0016 decision 5): a
//! directory is the plain server-rendered index linking the shared base
//! stylesheet, a file its bytes; a symlink inside the share does not widen
//! it; and a share token never reaches the trace
//! logs — neither from the `/s/{token}` path nor from the `X-Share-Token`
//! header.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use byteburrow::entity::storage;
use byteburrow::web::request_id;
use common::*;
use sea_orm::{ActiveModelTrait, Set};
use std::io::Write;
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::{MakeWriter, format::FmtSpan};

async fn fixture() -> (sea_orm::DatabaseConnection, String, std::path::PathBuf) {
    let db = test_db().await.clone();
    let owner = make_user(&db, "pub", "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    let mut am: storage::ActiveModel = stor.clone().into();
    am.ignore_patterns = Set(".git".into());
    let stor = am.update(&db).await.expect("ignore patterns");
    std::fs::create_dir_all(root.join("album/sub dir")).expect("mkdir");
    std::fs::create_dir_all(root.join("album/.git")).expect("mkdir");
    std::fs::write(root.join("album/.byteburrow-upload-x"), "partial").expect("write");
    std::fs::write(root.join("secret.txt"), "secret").expect("write");
    // An owner-made symlink in the share pointing elsewhere in the storage.
    std::os::unix::fs::symlink(root.join("secret.txt"), root.join("album/leak.txt"))
        .expect("symlink");
    std::fs::write(root.join("album/photo #1.jpg"), [0xFF, 0xD8, 0xFF, 0xE0]).expect("write");
    std::fs::write(root.join("album/notes.txt"), "hello").expect("write");
    let token = public_share(&db, &stor, "album", false).await;
    (db, token, root)
}

async fn get(
    db: &sea_orm::DatabaseConnection,
    uri: &str,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let req = Request::get(uri).body(Body::empty()).expect("req");
    send(full_app(db), req).await
}

#[test]
fn directory_is_a_plain_html_index_with_relative_links() {
    runtime().block_on(async {
        let (db, token, _) = fixture().await;
        let (s, h, html) = get(&db, &format!("/s/{token}/")).await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            h[header::CONTENT_TYPE]
                .to_str()
                .expect("ct")
                .starts_with("text/html")
        );
        assert!(
            html.contains("href=\"/base.css\""),
            "shared base CSS: {html}"
        );
        assert!(html.contains("href=\"sub%20dir/\""), "{html}");
        assert!(html.contains("href=\"photo%20%231.jpg\""), "{html}");
        assert!(html.contains("href=\"notes.txt\""), "{html}");
        assert!(!html.contains("<script"), "works without JavaScript");
        assert!(
            !html.contains("href=\"../\""),
            "no parent link above the share root"
        );
        assert!(html.contains("<title>Index of album"), "{html}");
        // Like the JSON listing: no upload temp files, no ignored names, no
        // symlink leading out of the share.
        for hidden in [".byteburrow-upload", ".git", "leak.txt"] {
            assert!(!html.contains(hidden), "{hidden}: {html}");
        }

        let (s, _, html) = get(&db, &format!("/s/{token}/sub%20dir/")).await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains("href=\"../\""), "{html}");

        let (s, h, _) = get(&db, &format!("/s/{token}")).await;
        assert_eq!(s, StatusCode::PERMANENT_REDIRECT);
        assert_eq!(h[header::LOCATION], format!("/s/{token}/"));
    });
}

#[test]
fn file_is_served_as_bytes_and_unknown_tokens_are_404() {
    runtime().block_on(async {
        let (db, token, _) = fixture().await;
        let (s, h, body) = get(&db, &format!("/s/{token}/notes.txt")).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "hello"));
        assert_eq!(h[header::CONTENT_TYPE], "text/plain");
        let (s, h, _) = get(&db, &format!("/s/{token}/photo%20%231.jpg")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h[header::CONTENT_TYPE], "image/jpeg");

        let req = Request::get(format!("/s/{token}/notes.txt"))
            .header(header::RANGE, "bytes=1-2")
            .body(Body::empty())
            .expect("req");
        let (s, _, body) = send(full_app(&db), req).await;
        assert_eq!((s, body.as_str()), (StatusCode::PARTIAL_CONTENT, "el"));

        let (s, h, body) = get(&db, "/s/not-a-token/").await;
        assert_eq!((s, body.as_str()), (StatusCode::NOT_FOUND, "404 Not Found"));
        assert_eq!(h[header::CONTENT_TYPE], "text/plain; charset=utf-8");
        let (s, _, _) = get(&db, &format!("/s/{token}/missing.txt")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    });
}

#[test]
fn a_symlink_in_the_share_does_not_widen_it() {
    runtime().block_on(async {
        let (db, token, _) = fixture().await;
        let (s, _, body) = get(&db, &format!("/s/{token}/leak.txt")).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(!body.contains("secret"), "{body}");
        let req = Request::get("/api/share/raw/leak.txt")
            .header("x-share-token", &token)
            .body(Body::empty())
            .expect("req");
        let (s, _, body) = send(full_app(&db), req).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(!body.contains("secret"), "{body}");
    });
}

/// A request from `ip` (the TCP peer, as `into_make_service_with_connect_info`
/// injects it), optionally carrying `X-Share-Token`.
fn from_ip(ip: &str, uri: &str, share_token: Option<&str>) -> Request<Body> {
    let addr: std::net::SocketAddr = format!("{ip}:0").parse().expect("addr");
    let mut req = Request::get(uri).extension(axum::extract::ConnectInfo(addr));
    if let Some(t) = share_token {
        req = req.header("x-share-token", t);
    }
    req.body(Body::empty()).expect("req")
}

#[test]
fn real_token_routers_throttle_only_token_misses_per_ip() {
    runtime().block_on(async {
        let (db, token, _) = fixture().await;
        // IPs of their own: the limiter is process-global.
        let (bad, good) = ("10.77.0.1", "10.77.0.2");
        // Hits over a valid link never count.
        for _ in 0..70 {
            let req = from_ip(good, &format!("/s/{token}/notes.txt"), None);
            assert_eq!(send(full_app(&db), req).await.0, StatusCode::OK);
        }
        for i in 0..60 {
            let req = from_ip(bad, &format!("/s/unknown-{i}/"), None);
            assert_eq!(send(full_app(&db), req).await.0, StatusCode::NOT_FOUND);
        }
        let req = from_ip(bad, "/s/unknown-61/", None);
        let (s, h, _) = send(full_app(&db), req).await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(h[header::RETRY_AFTER], "60");
        // The JSON token API shares the budget, even for a valid token.
        let req = from_ip(bad, "/api/share", Some(&token));
        assert_eq!(
            send(full_app(&db), req).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
        // Another IP with a valid token is unaffected.
        let req = from_ip(good, &format!("/s/{token}/"), None);
        assert_eq!(send(full_app(&db), req).await.0, StatusCode::OK);
        let req = from_ip(good, "/api/share", Some(&token));
        assert_eq!(send(full_app(&db), req).await.0, StatusCode::OK);
    });
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[test]
fn trace_logs_never_contain_a_share_token() {
    let logs = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_span_events(FmtSpan::FULL)
        .with_ansi(false)
        .finish();
    // Thread-local: `block_on` polls the requests on this thread.
    let _guard = tracing::subscriber::set_default(subscriber);
    runtime().block_on(async {
        let (db, token, _) = fixture().await;
        let app =
            || request_id::apply(byteburrow::web::routes()).with_state(make_state(db.clone()));
        for uri in [
            format!("/s/{token}/"),
            format!("/s/{token}/notes.txt"),
            format!("/s/{token}/missing.txt"),
        ] {
            let req = Request::get(uri).body(Body::empty()).expect("req");
            send(app(), req).await;
        }
        for uri in [
            "/api/share",
            "/api/share/entries",
            "/api/share/raw/notes.txt",
        ] {
            let req = Request::get(uri)
                .header("x-share-token", &token)
                .body(Body::empty())
                .expect("req");
            assert_eq!(send(app(), req).await.0, StatusCode::OK, "{uri}");
        }
        let text = String::from_utf8(logs.0.lock().expect("logs").clone()).expect("utf8");
        assert!(
            text.contains("/s/[redacted]/notes.txt"),
            "span recorded: {text}"
        );
        assert!(text.contains("/api/share/entries"), "span recorded: {text}");
        assert!(
            !text.contains(&token),
            "token leaked into the logs:\n{text}"
        );
    });
}
