//! The browsable index routes (`GET /{id}/index/{*path}` and
//! `GET /share/{share_id}/index/{*path}`): a regular file is served with its
//! detected content type and honours `Range`, a directory renders the HTML
//! listing, and only regular files are served — a symlink escaping the
//! storage root and a FIFO are rejected.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use byteburrow::web::storage as storage_web;
use common::*;
use std::os::unix::fs::symlink;
use std::path::Path;

struct Fixture {
    db: sea_orm::DatabaseConnection,
    bearer: String,
    /// `/{id}/index` (owner) and `/share/{share}/index` (recipient of `docs/`).
    storage_index: String,
    share_index: String,
    share_bearer: String,
}

/// `docs/hello.txt`, a symlink to a file outside the root in `docs/` and
/// the root, and a FIFO in `docs/`.
async fn fixture() -> Fixture {
    let db = test_db().await.clone();
    let owner = make_user(&db, "idx_owner", "pw").await;
    let recipient = make_user(&db, "idx_recip", "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    let docs = root.join("docs");
    std::fs::create_dir_all(&docs).expect("mkdir docs");
    std::fs::write(docs.join("hello.txt"), "hello world").expect("write file");

    let outside = root.with_extension("outside.txt");
    std::fs::write(&outside, "secret").expect("write outside file");
    symlink(&outside, docs.join("escape.txt")).expect("symlink");
    mkfifo(&docs.join("pipe"));

    let share = share_dir(&db, &stor, "docs", &recipient, false).await;
    Fixture {
        bearer: bearer(&db, &owner).await,
        share_bearer: bearer(&db, &recipient).await,
        storage_index: format!("/{}/index/docs", stor.id),
        share_index: format!("/share/{share}/index"),
        db,
    }
}

fn mkfifo(path: &Path) {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");
}

impl Fixture {
    async fn get(
        &self,
        auth: &str,
        uri: &str,
        range: Option<&str>,
    ) -> (StatusCode, axum::http::HeaderMap, String) {
        let mut req = Request::get(uri).header(header::AUTHORIZATION, auth);
        if let Some(r) = range {
            req = req.header(header::RANGE, r);
        }
        let app = storage_web::router().with_state(make_state(self.db.clone()));
        send(app, req.body(Body::empty()).expect("request")).await
    }
}

/// Shared assertions for one index base (`{base}/hello.txt` etc.).
async fn assert_index_behaviour(f: &Fixture, auth: &str, base: &str) {
    let (status, headers, body) = f.get(auth, &format!("{base}/hello.txt"), None).await;
    assert_eq!(status, StatusCode::OK, "{base}: file");
    assert_eq!(headers[header::CONTENT_TYPE], "text/plain");
    assert_eq!(body, "hello world");

    let (status, headers, body) = f
        .get(auth, &format!("{base}/hello.txt"), Some("bytes=0-3"))
        .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT, "{base}: range");
    assert_eq!(headers[header::CONTENT_LENGTH], "4");
    assert_eq!(body, "hell");

    let (status, _, body) = f.get(auth, &format!("{base}/escape.txt"), None).await;
    assert_ne!(status, StatusCode::OK, "{base}: escaping symlink served");
    assert!(!body.contains("secret"));

    let (status, _, _) = f.get(auth, &format!("{base}/pipe"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{base}: FIFO");

    let (status, _, _) = f.get(auth, &format!("{base}/missing.txt"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{base}: missing");

    let (status, headers, body) = f.get(auth, &format!("{base}/"), None).await;
    assert_eq!(status, StatusCode::OK, "{base}: listing");
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(body.contains("hello.txt"), "{base}: listing body: {body}");
}

#[test]
fn storage_index_serves_regular_files_and_lists_directories() {
    runtime().block_on(async {
        let f = fixture().await;
        assert_index_behaviour(&f, &f.bearer, &f.storage_index).await;
    });
}

#[test]
fn share_index_serves_regular_files_and_lists_directories() {
    runtime().block_on(async {
        let f = fixture().await;
        assert_index_behaviour(&f, &f.share_bearer, &f.share_index).await;
    });
}
