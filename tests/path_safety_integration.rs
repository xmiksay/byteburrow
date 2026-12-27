//! Regression suite for ADR 0005 path scoping: a share recipient must not
//! escape the shared subtree through `.`/`..` segments (raw or
//! percent-encoded, incl. an encoded `/`) or control characters — on the
//! generic REST routes, the share-by-id routes and every WebDAV verb including
//! the COPY/MOVE `Destination` header. Also pins the WebDAV COPY/MOVE
//! authorization rules (MOVE needs write on source and destination; no
//! cross-storage COPY/MOVE).
//!
//! Fixture: a storage owned by someone else with `ro/` (read-only share to
//! the recipient), `rw/` (writable share) and `other/` (not shared).

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::storage;
use byteburrow::web::{dav, storage as storage_web};
use common::*;
use std::path::PathBuf;

struct Fixture {
    stor: storage::Model,
    root: PathBuf,
    bearer: String,
    basic: String,
    rw_share: i32,
    db: sea_orm::DatabaseConnection,
}

async fn fixture() -> Fixture {
    let db = test_db().await.clone();
    let owner = make_user(&db, "owner", "owner-pw").await;
    let recipient = make_user(&db, "recip", "recip-pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    for (dir, file) in [("ro", "file.txt"), ("rw", "a.txt"), ("other", "secret.txt")] {
        std::fs::create_dir_all(root.join(dir)).expect("mkdir");
        std::fs::write(root.join(dir).join(file), dir).expect("write");
    }
    share_dir(&db, &stor, "ro", &recipient, false).await;
    let rw_share = share_dir(&db, &stor, "rw", &recipient, true).await;
    Fixture {
        bearer: bearer(&db, &recipient).await,
        basic: basic(&recipient.username, "recip-pw"),
        stor,
        root,
        rw_share,
        db,
    }
}

impl Fixture {
    async fn rest(&self, method: Method, uri: &str, body: Option<&str>) -> StatusCode {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, &self.bearer);
        if body.is_some() {
            req = req.header(header::CONTENT_TYPE, "application/json");
        }
        let req = req
            .body(Body::from(body.unwrap_or_default().to_string()))
            .expect("request");
        let app = storage_web::router().with_state(make_state(self.db.clone()));
        send(app, req).await.0
    }

    async fn dav(&self, method: &str, path: &str, dest: Option<&str>) -> StatusCode {
        let mut req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).expect("method"))
            .uri(format!("/dav/storage/{}/{path}", self.stor.id))
            .header(header::AUTHORIZATION, &self.basic);
        if let Some(d) = dest {
            req = req.header("destination", d);
        }
        let req = req.body(Body::from("x")).expect("request");
        let app = dav::router().with_state(make_state(self.db.clone()));
        send(app, req).await.0
    }

    fn dest(&self, path: &str) -> String {
        format!("http://localhost/dav/storage/{}/{path}", self.stor.id)
    }

    fn secret_intact(&self) {
        let got = std::fs::read_to_string(self.root.join("other/secret.txt")).expect("secret");
        assert_eq!(got, "other", "file outside the share must be untouched");
    }
}

const TRAVERSALS: [&str; 4] = [
    "rw/../other/secret.txt",
    "rw/%2e%2e/other/secret.txt",
    "rw/%2E%2E/other/secret.txt",
    "rw%2F..%2Fother%2Fsecret.txt",
];

#[test]
fn rest_reads_reject_dot_segments() {
    runtime().block_on(async {
        let f = fixture().await;
        let id = f.stor.id;
        assert_eq!(
            f.rest(Method::GET, &format!("/{id}/show/rw/a.txt"), None)
                .await,
            StatusCode::OK
        );
        for p in TRAVERSALS {
            for op in ["show", "raw", "list", "index"] {
                let s = f.rest(Method::GET, &format!("/{id}/{op}/{p}"), None).await;
                assert_eq!(s, StatusCode::BAD_REQUEST, "{op}/{p}");
            }
        }
        for p in ["rw/./a.txt", "rw/a%00b", "rw/a%0Ab"] {
            let s = f.rest(Method::GET, &format!("/{id}/show/{p}"), None).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{p}");
        }
    });
}

#[test]
fn rest_writes_reject_dot_segments() {
    runtime().block_on(async {
        let f = fixture().await;
        let id = f.stor.id;
        for p in TRAVERSALS {
            let upd = f
                .rest(Method::PUT, &format!("/{id}/update/{p}"), Some("\"pwned\""))
                .await;
            assert_eq!(upd, StatusCode::BAD_REQUEST, "update {p}");
            let rm = f
                .rest(Method::DELETE, &format!("/{id}/remove/{p}"), None)
                .await;
            assert_eq!(rm, StatusCode::BAD_REQUEST, "remove {p}");
        }
        // A body-borne destination is validated by the authz helper too.
        let body = r#"{"new_path":"rw/../other/moved.txt"}"#;
        let s = f
            .rest(Method::POST, &format!("/{id}/rename/rw/a.txt"), Some(body))
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(f.root.join("rw/a.txt").exists());
        f.secret_intact();
    });
}

#[test]
fn share_by_id_routes_reject_dot_segments() {
    runtime().block_on(async {
        let f = fixture().await;
        let sid = f.rw_share;
        assert_eq!(
            f.rest(Method::GET, &format!("/share/{sid}/show/a.txt"), None)
                .await,
            StatusCode::OK
        );
        for p in [
            "../other/secret.txt",
            "%2e%2e/other/secret.txt",
            "..%2Fother%2Fsecret.txt",
        ] {
            let s = f
                .rest(Method::GET, &format!("/share/{sid}/show/{p}"), None)
                .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{p}");
        }
        let body = r#"{"new_path":"../other/moved.txt"}"#;
        let s = f
            .rest(
                Method::POST,
                &format!("/share/{sid}/rename/a.txt"),
                Some(body),
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        f.secret_intact();
    });
}

#[test]
fn dav_verbs_reject_dot_segments() {
    runtime().block_on(async {
        let f = fixture().await;
        assert_eq!(f.dav("GET", "rw/a.txt", None).await, StatusCode::OK);
        for p in TRAVERSALS {
            for m in ["GET", "PUT", "DELETE", "PROPFIND"] {
                assert_eq!(f.dav(m, p, None).await, StatusCode::BAD_REQUEST, "{m} {p}");
            }
        }
        f.secret_intact();
    });
}

#[test]
fn dav_copy_move_reject_dot_segments_in_destination() {
    runtime().block_on(async {
        let f = fixture().await;
        for d in [
            "rw/../other/x.txt",
            "rw/%2e%2e/other/x.txt",
            "rw%2F..%2Fother%2Fx.txt",
        ] {
            for m in ["COPY", "MOVE"] {
                let s = f.dav(m, "rw/a.txt", Some(&f.dest(d))).await;
                assert_eq!(s, StatusCode::BAD_REQUEST, "{m} -> {d}");
            }
        }
        assert!(!f.root.join("other/x.txt").exists());
        assert!(f.root.join("rw/a.txt").exists());
    });
}

#[test]
fn dav_move_requires_write_on_source() {
    runtime().block_on(async {
        let f = fixture().await;
        let s = f
            .dav("MOVE", "ro/file.txt", Some(&f.dest("rw/stolen.txt")))
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(f.root.join("ro/file.txt").exists(), "read-only source kept");
        assert!(!f.root.join("rw/stolen.txt").exists());

        // COPY only reads the source, so a read-only share suffices.
        let s = f
            .dav("COPY", "ro/file.txt", Some(&f.dest("rw/copy.txt")))
            .await;
        assert_eq!(s, StatusCode::CREATED);
        assert!(f.root.join("ro/file.txt").exists());
    });
}

#[test]
fn dav_move_requires_write_on_destination() {
    runtime().block_on(async {
        let f = fixture().await;
        let s = f.dav("MOVE", "rw/a.txt", Some(&f.dest("ro/a.txt"))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(f.root.join("rw/a.txt").exists());
    });
}

#[test]
fn dav_rejects_cross_storage_copy_and_move() {
    runtime().block_on(async {
        let f = fixture().await;
        let dest = format!("http://localhost/dav/storage/{}/x.txt", f.stor.id + 100_000);
        for m in ["COPY", "MOVE"] {
            assert_eq!(
                f.dav(m, "rw/a.txt", Some(&dest)).await,
                StatusCode::BAD_REQUEST,
                "{m}"
            );
        }
    });
}

#[test]
fn dav_move_percent_decodes_destination() {
    runtime().block_on(async {
        let f = fixture().await;
        let s = f
            .dav("MOVE", "rw/a.txt", Some(&f.dest("rw/b%20c.txt")))
            .await;
        assert_eq!(s, StatusCode::CREATED);
        assert!(f.root.join("rw/b c.txt").exists(), "decoded name used");
        assert!(!f.root.join("rw/b%20c.txt").exists());
    });
}
