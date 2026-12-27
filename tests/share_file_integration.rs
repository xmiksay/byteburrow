//! Shares whose root is a *file* (review of #90): a path under the shared
//! file is a 404, never a 500 (ENOTDIR), on `/s/{token}/…` and on
//! `/api/share/…`; a writable file share can be updated through
//! `PUT /api/share/raw`; and active content (HTML, SVG, any XML type) is served under a
//! `Content-Security-Policy: sandbox` so it never runs as the app.

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::auth::Auth;
use byteburrow::entity::entry::{self, EntryType};
use byteburrow::entity::{shared, storage};
use chrono::Utc;
use common::*;
use sea_orm::{ActiveModelTrait, DatabaseConnection, Set};

/// A public link on the regular file `path`; returns the plaintext token.
async fn file_share(
    db: &DatabaseConnection,
    stor: &storage::Model,
    path: &str,
    can_write: bool,
) -> String {
    let now = Utc::now().naive_utc();
    let e = entry::ActiveModel {
        storage_id: Set(stor.id),
        user_id: Set(stor.default_user),
        group_id: Set(stor.default_group),
        parent_id: Set(None),
        path: Set(path.to_string()),
        entry_type: Set(EntryType::File),
        notify: Set(false),
        size: Set(0),
        modified_at: Set(now),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert entry");
    let token = format!("tok{}", uniq()).replace('_', "");
    shared::ActiveModel {
        path_id: Set(e.id),
        owner_id: Set(stor.default_user),
        token: Set(Some(Auth::hash_token(&token))),
        can_write: Set(can_write),
        user_ids: Set(vec![]),
        group_ids: Set(vec![]),
        expires_at: Set(None),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert share");
    token
}

async fn call(
    db: &DatabaseConnection,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: &'static str,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        req = req.header("x-share-token", token);
    }
    send(full_app(db), req.body(Body::from(body)).expect("req")).await
}

#[test]
fn sub_paths_of_a_file_share_are_404_not_500() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "fs404", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        std::fs::write(root.join("doc.txt"), "doc").expect("write");
        let token = file_share(&db, &stor, "doc.txt", false).await;

        let (s, _, body) = call(&db, Method::GET, &format!("/s/{token}/"), None, "").await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "doc"));
        let (s, _, body) = call(&db, Method::GET, "/api/share/raw", Some(&token), "").await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "doc"));

        for (uri, tok) in [
            (format!("/s/{token}/anything"), None),
            ("/api/share/raw/x".to_string(), Some(token.as_str())),
            (
                "/api/share/entries?path=x".to_string(),
                Some(token.as_str()),
            ),
            (format!("/api/storage/{}/raw/doc.txt/x", stor.id), None),
        ] {
            let mut req = Request::get(&uri);
            req = match tok {
                Some(t) => req.header("x-share-token", t),
                None => req.header(header::AUTHORIZATION, bearer(&db, &owner).await),
            };
            let (s, _, body) = send(full_app(&db), req.body(Body::empty()).expect("req")).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{uri}: {body}");
            assert!(!body.contains(root.to_str().expect("utf8")), "{body}");
        }
    });
}

#[test]
fn writable_file_share_can_be_updated_through_the_token() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "fsput", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        std::fs::write(root.join("ro.txt"), "old").expect("write");
        std::fs::write(root.join("rw.txt"), "old").expect("write");
        let ro = file_share(&db, &stor, "ro.txt", false).await;
        let rw = file_share(&db, &stor, "rw.txt", true).await;

        let (s, _, _) = call(&db, Method::PUT, "/api/share/raw", Some(&ro), "new").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(
            std::fs::read_to_string(root.join("ro.txt")).expect("r"),
            "old"
        );

        let (s, _, body) = call(&db, Method::PUT, "/api/share/raw", Some(&rw), "new").await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            std::fs::read_to_string(root.join("rw.txt")).expect("r"),
            "new"
        );
        // Nothing can be created *under* a file.
        let (s, _, _) = call(&db, Method::PUT, "/api/share/raw/x", Some(&rw), "x").await;
        assert!(s.is_client_error(), "{s}");
    });
}

#[test]
fn active_content_is_sandboxed() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "fscsp", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        std::fs::create_dir_all(root.join("pub")).expect("mkdir");
        std::fs::write(root.join("pub/evil.html"), "<script>x()</script>").expect("w");
        std::fs::write(root.join("pub/evil.svg"), "<svg/>").expect("w");
        std::fs::write(root.join("pub/feed.rss"), "<rss/>").expect("w");
        std::fs::write(root.join("pub/style.xsl"), "<xsl/>").expect("w");
        std::fs::write(root.join("pub/ok.txt"), "ok").expect("w");
        let token = public_share(&db, &stor, "pub", false).await;

        for name in ["evil.html", "evil.svg", "feed.rss", "style.xsl"] {
            let (s, h, _) = call(&db, Method::GET, &format!("/s/{token}/{name}"), None, "").await;
            assert_eq!(s, StatusCode::OK, "{name}");
            assert_eq!(h[header::CONTENT_SECURITY_POLICY], "sandbox", "{name}");
        }
        let (_, h, _) = call(&db, Method::GET, &format!("/s/{token}/ok.txt"), None, "").await;
        assert!(h.get(header::CONTENT_SECURITY_POLICY).is_none());
    });
}
