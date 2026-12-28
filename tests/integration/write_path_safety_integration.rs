//! Guard rails of the single write path (issue #89 review): a move/copy onto
//! an ancestor of its source is refused before anything is deleted, plain
//! renames never replace an existing destination, copies do not follow
//! symlinks, uploads are capped, and deleting entries or a whole storage
//! cleans up their tasks and per-hash data.

use crate::common;
use uuid::Uuid;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use byteburrow::entity::{entry, meta, shared, task};
use byteburrow::job::queue;
use byteburrow::storage::{Storage, purge_storage};
use byteburrow::web::AppState;
use common::{
    bearer, make_state, make_storage, make_user, public_share, runtime, send, share_dir, test_db,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};

async fn row(db: &DatabaseConnection, storage_id: Uuid, path: &str) -> Option<entry::Model> {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
}

fn dav(method: &str, storage_id: Uuid, from: &str, to: &str, auth: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(format!("/dav/storage/{storage_id}/{from}"))
        .header("Authorization", auth)
        .header(
            "Destination",
            format!("http://localhost/dav/storage/{storage_id}/{to}"),
        )
        .body(Body::empty())
        .unwrap()
}

/// DAV MOVE/COPY `a/b` → `a` (Overwrite: T by default), a recipient's
/// rename of `s/sub` onto the shared `s` and a token holder's rename to `""`
/// (the share root itself) are refused; nothing is deleted.
#[test]
fn move_or_copy_onto_an_ancestor_is_refused_without_deleting() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "anc", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());
        storage.put_bytes(db, "a/b/f.txt", b"keep").await.unwrap();
        let auth = bearer(db, &owner).await;
        let app = byteburrow::web::routes().with_state(make_state(db.clone()));

        for method in ["MOVE", "COPY"] {
            let (status, _, body) =
                send(app.clone(), dav(method, stor.id, "a/b", "a", &auth)).await;
            assert!(status.is_client_error(), "{method}: {status} {body}");
            assert!(root.join("a/b/f.txt").exists(), "{method} kept the source");
            assert!(row(db, stor.id, "a/b/f.txt").await.is_some());
        }

        // A writable share on `s`: renaming `s/sub` to "" targets `s` itself.
        let recipient = make_user(db, "ancrcpt", "pw").await;
        let share_id = share_dir(db, &stor, "s", &recipient, true).await;
        storage.put_bytes(db, "s/sub/g.txt", b"keep").await.unwrap();
        let req = Request::builder()
            .method("PATCH")
            .uri(format!("/api/storage/{}/entries?path=s/sub", stor.id))
            .header("Authorization", bearer(db, &recipient).await)
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"path":"s"}"#))
            .unwrap();
        let (status, _, body) = send(app.clone(), req).await;
        assert!(status.is_client_error(), "{status} {body}");
        let token = public_share(db, &stor, "s", true).await;
        let req = Request::builder()
            .method("PATCH")
            .uri("/api/share/entries?path=sub")
            .header("x-share-token", &token)
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"path":""}"#))
            .unwrap();
        let (status, _, body) = send(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(root.join("s/sub/g.txt").exists());
        assert!(
            shared::Entity::find_by_id(share_id)
                .one(db)
                .await
                .unwrap()
                .is_some(),
            "the share survives"
        );
        std::fs::remove_dir_all(root).ok();
    });
}

/// A REST rename onto an existing folder is a 409 and touches neither side;
/// a DAV MOVE with `Overwrite: T` replaces it.
#[test]
fn plain_rename_never_replaces_an_existing_destination() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "noover", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());
        storage.put_bytes(db, "src/a.txt", b"a").await.unwrap();
        let victim = storage.put_bytes(db, "dst/b.txt", b"b").await.unwrap();
        let auth = bearer(db, &owner).await;
        let app = byteburrow::web::routes().with_state(make_state(db.clone()));

        let req = Request::builder()
            .method("PATCH")
            .uri(format!("/api/storage/{}/entries?path=src", stor.id))
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"path":"dst"}"#))
            .unwrap();
        let (status, _, body) = send(app.clone(), req).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(root.join("dst/b.txt").exists() && root.join("src/a.txt").exists());
        assert_eq!(
            row(db, stor.id, "dst/b.txt").await.map(|r| r.id),
            Some(victim.id)
        );

        let (status, _, body) = send(app, dav("MOVE", stor.id, "src", "dst", &auth)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert!(root.join("dst/a.txt").exists() && !root.join("dst/b.txt").exists());
        assert!(row(db, stor.id, "dst/b.txt").await.is_none());
        std::fs::remove_dir_all(root).ok();
    });
}

/// COPY of a tree holding a symlink loop and a symlink out of the storage
/// terminates, copies the regular files and neither symlink.
#[test]
fn copy_skips_symlinks_inside_the_tree() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "cpsym", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let outside = std::env::temp_dir().join(format!("bb_outside_{}", common::uniq()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
        std::fs::create_dir_all(root.join("t/sub")).unwrap();
        std::fs::write(root.join("t/sub/f.txt"), b"f").unwrap();
        std::os::unix::fs::symlink(root.join("t"), root.join("t/sub/loop")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("t/out")).unwrap();

        Storage::new(stor.clone())
            .copy(db, "t", "u", false)
            .await
            .expect("copy terminates");
        assert!(root.join("u/sub/f.txt").exists());
        assert!(std::fs::symlink_metadata(root.join("u/sub/loop")).is_err());
        assert!(std::fs::symlink_metadata(root.join("u/out")).is_err());
        assert!(row(db, stor.id, "u/sub/f.txt").await.is_some());
        let leftovers = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".byteburrow-upload-")
            });
        assert!(!leftovers, "the temp tree was renamed into place");
        std::fs::remove_dir_all(root).ok();
        std::fs::remove_dir_all(outside).ok();
    });
}

/// An upload over `max_upload_bytes` is a 413 and leaves neither the file
/// nor its temp behind.
#[test]
fn uploads_over_the_cap_are_refused() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "cap", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let base = make_state(db.clone());
        let mut config = base.config.clone();
        config.max_upload_bytes = 8;
        let state = Arc::new(AppState {
            db: db.clone(),
            config,
            jinja: byteburrow::web::build_jinja().expect("compile templates"),
            notify_reload: base.notify_reload.clone(),
            workers: Default::default(),
        });
        let app = byteburrow::web::routes().with_state(state);
        let auth = bearer(db, &owner).await;
        for (uri, body) in [
            (format!("/api/storage/{}/raw/big.bin", stor.id), "123456789"),
            (format!("/dav/storage/{}/big.bin", stor.id), "123456789"),
        ] {
            let req = Request::builder()
                .method("PUT")
                .uri(&uri)
                .header("Authorization", &auth)
                .body(Body::from(body))
                .unwrap();
            let (status, _, text) = send(app.clone(), req).await;
            assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{uri}: {text}");
        }
        let req = Request::builder()
            .method("PUT")
            .uri(format!("/api/storage/{}/raw/ok.bin", stor.id))
            .header("Authorization", &auth)
            .body(Body::from("12345678"))
            .unwrap();
        assert_eq!(send(app, req).await.0, StatusCode::OK);
        // Give the temp guard's blocking removal a moment.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["ok.bin".to_string()]);
        std::fs::remove_dir_all(root).ok();
    });
}

/// Removing an entry drops its re-hash task; purging a storage
/// garbage-collects the per-hash data only it referenced.
#[test]
fn deletes_clean_up_rehash_tasks_and_storage_content() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "purge", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());

        std::fs::write(root.join("ext.txt"), b"external").unwrap();
        let ext = storage.ensure_entry(db, "ext.txt").await.unwrap();
        let rehash = || async {
            task::Entity::find()
                .filter(task::Column::Kind.eq(queue::KIND_HASH))
                .filter(task::Column::ParamsKey.eq(ext.id.to_string()))
                .one(db)
                .await
                .unwrap()
        };
        assert!(rehash().await.is_some(), "external file queued for hashing");
        storage.remove(db, "ext.txt").await.unwrap();
        assert!(rehash().await.is_none(), "its re-hash task went with it");

        let content = format!("purge {}", common::uniq());
        let f = storage
            .put_bytes(db, "f.txt", content.as_bytes())
            .await
            .unwrap();
        let hash = f.hash.unwrap();
        meta::ActiveModel {
            hash: Set(hash.clone()),
            tags: Set(vec![]),
            keywords: Set(vec![]),
            custom: Set(serde_json::json!({})),
        }
        .insert(db)
        .await
        .unwrap();
        assert!(purge_storage(db, stor.id).await.unwrap());
        assert!(row(db, stor.id, "f.txt").await.is_none());
        assert!(
            meta::Entity::find_by_id(hash.clone())
                .one(db)
                .await
                .unwrap()
                .is_none()
        );
        let tasks = task::Entity::find()
            .filter(task::Column::Hash.eq(hash))
            .one(db)
            .await
            .unwrap();
        assert!(tasks.is_none());
        std::fs::remove_dir_all(root).ok();
    });
}
