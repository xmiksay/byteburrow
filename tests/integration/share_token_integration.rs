//! Shares as an auth scope (ADR 0016 decisions 3–4): a token holder uses the
//! `/api/share/…` JSON API with `X-Share-Token`, served by the same handlers
//! as `/api/storage/{id}/…`, confined to the share's subtree with
//! share-relative paths — it never sees the share's storage path. Logged-in
//! recipients find their shares in `GET /api/shares/with-me` (storage id +
//! root path) and browse them through the storage routes.

use crate::common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::*;

/// Storage path of the share: deep enough that a leak is unmistakable.
const ROOT: &str = "private-area/team-docs";

struct Fixture {
    db: sea_orm::DatabaseConnection,
    root: std::path::PathBuf,
    ro: String,
    rw: String,
}

async fn fixture() -> Fixture {
    let db = test_db().await.clone();
    let owner = make_user(&db, "tok", "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    std::fs::create_dir_all(root.join(ROOT).join("sub")).expect("mkdir");
    std::fs::write(root.join(ROOT).join("sub/a.txt"), "inside").expect("write");
    std::fs::write(root.join("private-area/secret.txt"), "secret").expect("write");
    let ro = public_share(&db, &stor, ROOT, false).await;
    let rw = public_share(&db, &stor, ROOT, true).await;
    Fixture { db, root, ro, rw }
}

impl Fixture {
    async fn call(
        &self,
        token: &str,
        method: Method,
        uri: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-share-token", token);
        let body = match body {
            Some(json) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let (status, _, text) = send(full_app(&self.db), req.body(body).expect("req")).await;
        (status, text)
    }
}

#[test]
fn token_holder_sees_share_relative_paths_only() {
    runtime().block_on(async {
        let f = fixture().await;
        let (s, info) = f.call(&f.ro, Method::GET, "/api/share", None).await;
        assert_eq!(s, StatusCode::OK, "{info}");
        let info: serde_json::Value = serde_json::from_str(&info).expect("json");
        assert_eq!(info["name"], "team-docs");
        assert_eq!(info["entry_type"], "Directory");
        assert_eq!(info["can_write"], false);

        let (s, root) = f.call(&f.ro, Method::GET, "/api/share/entries", None).await;
        assert_eq!(s, StatusCode::OK, "{root}");
        let (s, sub) = f
            .call(&f.ro, Method::GET, "/api/share/entries?path=sub", None)
            .await;
        assert_eq!(s, StatusCode::OK, "{sub}");
        let listing: serde_json::Value = serde_json::from_str(&sub).expect("json");
        assert_eq!(listing["path"], "sub");
        assert_eq!(listing["entries"][0]["path"], "sub/a.txt");
        // No storage, entry, parent or owner ids reach a token holder.
        assert!(listing["storage_id"].is_null(), "{sub}");
        for field in ["id", "storage_id", "parent_id", "user_id", "group_id"] {
            assert!(listing["entries"][0][field].is_null(), "{field}: {sub}");
        }

        for body in [&root, &sub] {
            assert!(
                !body.contains("private-area"),
                "storage path leaked: {body}"
            );
        }
        let (s, body) = f
            .call(&f.ro, Method::GET, "/api/share/raw/sub/a.txt", None)
            .await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "inside"));
        // Error bodies do not echo storage paths either.
        let (s, body) = f
            .call(&f.ro, Method::GET, "/api/share/raw/sub/missing.txt", None)
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert!(!body.contains("private-area"), "{body}");
    });
}

#[test]
fn token_cannot_leave_the_share() {
    runtime().block_on(async {
        let f = fixture().await;
        for uri in [
            "/api/share/raw/../secret.txt",
            "/api/share/raw/%2e%2e/secret.txt",
            "/api/share/entries?path=..",
            "/api/share/entries?path=sub%2F..%2F..",
        ] {
            let (s, body) = f.call(&f.rw, Method::GET, uri, None).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{uri}");
            assert!(!body.contains("secret"), "{uri}: {body}");
        }
        let (s, _) = f
            .call(&f.rw, Method::DELETE, "/api/share/entries?path=", None)
            .await;
        assert_eq!(
            s,
            StatusCode::BAD_REQUEST,
            "the share root cannot be removed"
        );
        assert!(f.root.join(ROOT).exists());
        // An unknown token is 404, a missing one 401.
        let (s, _) = f
            .call("nope", Method::GET, "/api/share/entries", None)
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let req = Request::get("/api/share/entries")
            .body(Body::empty())
            .expect("req");
        assert_eq!(send(full_app(&f.db), req).await.0, StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn read_only_token_cannot_write_and_writable_token_can() {
    runtime().block_on(async {
        let f = fixture().await;
        let create = serde_json::json!({"path": "new", "entry_type": "Directory"});
        let (s, _) = f
            .call(
                &f.ro,
                Method::POST,
                "/api/share/entries",
                Some(create.clone()),
            )
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = f
            .call(&f.ro, Method::PUT, "/api/share/raw/x.txt", None)
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(!f.root.join(ROOT).join("new").exists());

        let (s, body) = f
            .call(&f.rw, Method::POST, "/api/share/entries", Some(create))
            .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(f.root.join(ROOT).join("new").is_dir());

        let req = Request::builder()
            .method(Method::PUT)
            .uri("/api/share/raw/new/up%20load.txt")
            .header("x-share-token", &f.rw)
            .body(Body::from("bytes"))
            .expect("req");
        assert_eq!(send(full_app(&f.db), req).await.0, StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(f.root.join(ROOT).join("new/up load.txt")).expect("file"),
            "bytes"
        );

        let rename = serde_json::json!({"path": "new/moved.txt"});
        let (s, _) = f
            .call(
                &f.rw,
                Method::PATCH,
                "/api/share/entries?path=new/up%20load.txt",
                Some(rename),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = f
            .call(
                &f.rw,
                Method::DELETE,
                "/api/share/entries?path=new/moved.txt",
                None,
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        assert!(!f.root.join(ROOT).join("new/moved.txt").exists());
        assert!(f.root.join("private-area/secret.txt").exists());
    });
}

#[test]
fn recipients_use_storage_routes_from_with_me() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "wm_owner", "pw").await;
        let recipient = make_user(&db, "wm_recip", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        std::fs::create_dir_all(root.join("shared")).expect("mkdir");
        std::fs::write(root.join("shared/f.txt"), "hi").expect("write");
        let share_id = share_dir(&db, &stor, "shared", &recipient, false).await;
        let auth = bearer(&db, &recipient).await;
        let get = |uri: String| {
            let auth = auth.clone();
            let db = db.clone();
            async move {
                let req = Request::get(uri)
                    .header(header::AUTHORIZATION, auth)
                    .body(Body::empty())
                    .expect("req");
                let (s, _, body) = send(full_app(&db), req).await;
                (s, body)
            }
        };
        let (s, body) = get("/api/shares/with-me".into()).await;
        assert_eq!(s, StatusCode::OK);
        let shares: serde_json::Value = serde_json::from_str(&body).expect("json");
        let mine = shares
            .as_array()
            .expect("array")
            .iter()
            .find(|s| s["id"] == share_id.to_string())
            .expect("share listed");
        assert_eq!(mine["storage_id"], stor.id.to_string());
        assert_eq!(mine["path"], "shared");
        assert_eq!(mine["entry_type"], "Directory");

        let (s, body) = get(format!("/api/storage/{}/entries?path=shared", stor.id)).await;
        assert_eq!(s, StatusCode::OK);
        let listing: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(listing["storage_id"], stor.id.to_string());
        assert_eq!(listing["entries"][0]["storage_id"], stor.id.to_string());
        let (s, body) = get(format!("/api/storage/{}/raw/shared/f.txt", stor.id)).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "hi"));
        // The share-by-id routes are gone; the share id is management only.
        let (s, _) = get(format!("/api/shares/{share_id}")).await;
        assert_eq!(
            s,
            StatusCode::FORBIDDEN,
            "recipients do not manage the share"
        );
    });
}

#[test]
fn recipients_cannot_remove_or_move_the_share_root() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "sr_owner", "pw").await;
        let recipient = make_user(&db, "sr_recip", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        std::fs::create_dir_all(root.join("shared")).expect("mkdir");
        std::fs::write(root.join("shared/f.txt"), "hi").expect("write");
        std::fs::write(root.join("shared/g.txt"), "hi").expect("write");
        share_dir(&db, &stor, "shared", &recipient, true).await;
        let auth = bearer(&db, &recipient).await;
        let call = |method: Method, uri: String, body: Option<serde_json::Value>| {
            let auth = auth.clone();
            let db = db.clone();
            async move {
                let mut req = Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(header::AUTHORIZATION, auth);
                let body = match body {
                    Some(json) => {
                        req = req.header(header::CONTENT_TYPE, "application/json");
                        Body::from(json.to_string())
                    }
                    None => Body::empty(),
                };
                send(full_app(&db), req.body(body).expect("req")).await.0
            }
        };
        let entries = format!("/api/storage/{}/entries", stor.id);

        let s = call(Method::DELETE, format!("{entries}?path=shared"), None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "share root removed");
        let moved = serde_json::json!({"path": "shared/inner"});
        let s = call(Method::PATCH, format!("{entries}?path=shared"), Some(moved)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "share root moved");
        let onto = serde_json::json!({"path": "shared"});
        let s = call(
            Method::PATCH,
            format!("{entries}?path=shared/f.txt"),
            Some(onto),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "moved onto the share root");
        assert!(root.join("shared/f.txt").is_file());

        // Inside the share the recipient may still move and remove.
        let rename = serde_json::json!({"path": "shared/h.txt"});
        let s = call(
            Method::PATCH,
            format!("{entries}?path=shared/f.txt"),
            Some(rename),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let s = call(Method::DELETE, format!("{entries}?path=shared/g.txt"), None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(root.join("shared/h.txt").is_file());
        assert!(!root.join("shared/g.txt").exists());

        // The owner is not restricted by the share.
        let owner_auth = bearer(&db, &owner).await;
        let req = Request::delete(format!("{entries}?path=shared"))
            .header(header::AUTHORIZATION, owner_auth)
            .body(Body::empty())
            .expect("req");
        assert_eq!(send(full_app(&db), req).await.0, StatusCode::OK);
        assert!(!root.join("shared").exists());
    });
}

/// Tags live on the per-hash `meta` row, global to every copy of the
/// content: a token holder — even of a writable share — cannot set them.
#[test]
fn token_holders_cannot_change_tags() {
    runtime().block_on(async {
        let f = fixture().await;
        let tags = serde_json::json!({"tags": [1]});
        let (s, body) = f
            .call(
                &f.rw,
                Method::PUT,
                "/api/share/entries/tags?path=sub/a.txt",
                Some(tags),
            )
            .await;
        assert!(
            matches!(s, StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED),
            "{s}: {body}"
        );
        assert!(!body.contains("Tags updated"), "{body}");
    });
}
