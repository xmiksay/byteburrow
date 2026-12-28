//! The browsable index routes (`GET /api/storage/{id}/index/{*path}` and the
//! public link `GET /s/{token}/{*path}`, ADR 0016): a regular file is served
//! with its detected content type and honours `Range`, a directory renders
//! the HTML listing, and only regular files are served — a symlink escaping
//! the storage root and a FIFO are rejected. Index auth is an app password
//! (Basic) or the web session cookie, never an account password or a Bearer
//! session token, and the index is GET-only.

use crate::common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::*;
use std::os::unix::fs::symlink;
use std::path::Path;

struct Fixture {
    db: sea_orm::DatabaseConnection,
    /// Owner credentials: an app password (Basic) and the session cookie.
    app_password: String,
    cookie: String,
    /// The recipient of `docs/` on the storage index, by session cookie.
    recipient_cookie: String,
    /// Account-password Basic and a Bearer session token (both refused).
    account_basic: String,
    bearer: String,
    /// `/api/storage/{id}/index/docs` and the public link `/s/{token}`.
    storage_index: String,
    public_index: String,
}

/// `docs/hello.txt`, a symlink to a file outside the root in `docs/` and
/// the root, and a FIFO in `docs/`.
async fn fixture() -> Fixture {
    let db = test_db().await.clone();
    let owner = make_user(&db, "idx_owner", "owner-pw").await;
    let recipient = make_user(&db, "idx_recip", "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    let docs = root.join("docs");
    std::fs::create_dir_all(&docs).expect("mkdir docs");
    std::fs::write(docs.join("hello.txt"), "hello world").expect("write file");

    let outside = root.with_extension("outside.txt");
    std::fs::write(&outside, "secret").expect("write outside file");
    symlink(&outside, docs.join("escape.txt")).expect("symlink");
    mkfifo(&docs.join("pipe"));

    share_dir(&db, &stor, "docs", &recipient, false).await;
    let token = public_share(&db, &stor, "docs", false).await;
    Fixture {
        app_password: app_password_basic(&db, &owner).await,
        cookie: session_cookie(&db, &owner).await,
        recipient_cookie: session_cookie(&db, &recipient).await,
        account_basic: basic(&owner.username, "owner-pw"),
        bearer: bearer(&db, &owner).await,
        storage_index: format!("/api/storage/{}/index/docs", stor.id),
        public_index: format!("/s/{token}"),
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
    /// GET `uri`; `auth` is an `Authorization` value, a `session_token=`
    /// cookie, or empty for an anonymous request.
    async fn get(
        &self,
        auth: &str,
        uri: &str,
        range: Option<&str>,
    ) -> (StatusCode, axum::http::HeaderMap, String) {
        let mut req = Request::get(uri);
        if auth.starts_with("session_token=") {
            req = req.header(header::COOKIE, auth);
        } else if !auth.is_empty() {
            req = req.header(header::AUTHORIZATION, auth);
        }
        if let Some(r) = range {
            req = req.header(header::RANGE, r);
        }
        send(
            full_app(&self.db),
            req.body(Body::empty()).expect("request"),
        )
        .await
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
        assert_index_behaviour(&f, &f.app_password, &f.storage_index).await;
        assert_index_behaviour(&f, &f.cookie, &f.storage_index).await;
        // A share recipient browses its subtree on the storage index.
        assert_index_behaviour(&f, &f.recipient_cookie, &f.storage_index).await;
    });
}

#[test]
fn public_link_serves_regular_files_and_lists_directories() {
    runtime().block_on(async {
        let f = fixture().await;
        assert_index_behaviour(&f, "", &f.public_index).await;
    });
}

#[test]
fn index_refuses_account_password_and_bearer_session() {
    runtime().block_on(async {
        let f = fixture().await;
        let uri = format!("{}/hello.txt", f.storage_index);
        for auth in [&f.account_basic, &f.bearer] {
            let (status, headers, _) = f.get(auth, &uri, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{auth}");
            assert!(headers.contains_key(header::WWW_AUTHENTICATE));
        }
        let (status, _, _) = f.get("", &uri, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "anonymous");
    });
}

#[test]
fn cookie_index_is_get_only() {
    runtime().block_on(async {
        let f = fixture().await;
        let uri = format!("{}/hello.txt", f.storage_index);
        for method in [Method::PUT, Method::POST, Method::DELETE] {
            let req = Request::builder()
                .method(method.clone())
                .uri(&uri)
                .header(header::COOKIE, &f.cookie)
                .body(Body::from("pwned"))
                .expect("request");
            let (status, _, _) = send(full_app(&f.db), req).await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
        }
        let (status, _, body) = f.get(&f.cookie, &uri, None).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "hello world"));
    });
}

#[test]
fn directory_without_trailing_slash_redirects() {
    runtime().block_on(async {
        let f = fixture().await;
        for (auth, base) in [(f.cookie.as_str(), &f.storage_index), ("", &f.public_index)] {
            let (status, headers, _) = f.get(auth, base, None).await;
            assert_eq!(status, StatusCode::PERMANENT_REDIRECT, "{base}");
            assert_eq!(headers[header::LOCATION], format!("{base}/"));
        }
    });
}
