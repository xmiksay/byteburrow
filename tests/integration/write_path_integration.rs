//! ADR 0011 "To validate" for the single write path (issue #89): concurrent
//! writes converge on one row, a directory rename keeps shares and flags on
//! its children, uploads are streamed (REST and DAV), copies carry the hash,
//! and per-hash data is garbage-collected only with the last reference.

use crate::common;
use uuid::Uuid;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use byteburrow::entity::{entry, meta, photo, shared, task};
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use chrono::Utc;
use common::{bearer, make_state, make_storage, make_user, runtime, send, test_db};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    Set,
};
use sha2::{Digest, Sha256};

async fn row(db: &DatabaseConnection, storage_id: Uuid, path: &str) -> Option<entry::Model> {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
}

async fn rows_at(db: &DatabaseConnection, storage_id: Uuid, path: &str) -> u64 {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .count(db)
        .await
        .expect("count entries")
}

async fn share(db: &DatabaseConnection, path_id: Uuid, owner: Uuid) -> shared::Model {
    shared::ActiveModel {
        path_id: Set(path_id),
        owner_id: Set(owner),
        token: Set(None),
        can_write: Set(false),
        user_ids: Set(vec![]),
        group_ids: Set(vec![]),
        expires_at: Set(None),
        created_at: Set(Utc::now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert share")
}

/// N parallel writers (uploads, reconciles, mkdirs) on one path → one row.
#[test]
fn concurrent_writes_on_one_path_leave_one_row() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "conc", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = std::sync::Arc::new(Storage::new(stor.clone()));

        let mut puts = tokio::task::JoinSet::new();
        for i in 0..16 {
            let (s, db) = (storage.clone(), db.clone());
            puts.spawn(async move {
                let body = format!("writer {i}");
                s.put_bytes(&db, "dir/same.txt", body.as_bytes()).await
            });
        }
        while let Some(r) = puts.join_next().await {
            r.expect("join").expect("put");
        }
        assert_eq!(rows_at(db, stor.id, "dir/same.txt").await, 1);
        assert_eq!(rows_at(db, stor.id, "dir").await, 1, "one ancestor row");

        // The stored hash is the content that won the last rename.
        let on_disk = std::fs::read(root.join("dir/same.txt")).unwrap();
        let r = row(db, stor.id, "dir/same.txt").await.unwrap();
        assert_eq!(r.hash, Some(Sha256::digest(&on_disk).to_vec()));

        std::fs::write(root.join("external.txt"), b"x").unwrap();
        let mut others = tokio::task::JoinSet::new();
        for i in 0..16 {
            let (s, db) = (storage.clone(), db.clone());
            others.spawn(async move {
                if i % 2 == 0 {
                    s.ensure_entry(&db, "external.txt").await.map(|_| ())
                } else {
                    s.mkdir(&db, "made/twice").await.map(|_| ())
                }
            });
        }
        while let Some(r) = others.join_next().await {
            r.expect("join").expect("reconcile / mkdir");
        }
        assert_eq!(rows_at(db, stor.id, "external.txt").await, 1);
        assert_eq!(rows_at(db, stor.id, "made/twice").await, 1);
        assert_eq!(rows_at(db, stor.id, "made").await, 1);
        std::fs::remove_dir_all(root).ok();
    });
}

/// Renaming a directory over REST moves the rows with their ids: shares on
/// the directory and on a nested child, and the notify flag, survive.
#[test]
fn directory_rename_keeps_shares_and_flags_on_children() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ren", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());

        let child = storage
            .put_bytes(db, "album/2024/a.jpg", b"photo")
            .await
            .unwrap();
        let dir = row(db, stor.id, "album").await.expect("ancestor row");
        storage.set_notify(db, "album/2024", true).await.unwrap();
        let dir_share = share(db, dir.id, owner.id).await;
        let child_share = share(db, child.id, owner.id).await;

        let app = byteburrow::web::routes().with_state(make_state(db.clone()));
        let req = Request::builder()
            .method("PATCH")
            .uri(format!("/api/storage/{}/entries?path=album", stor.id))
            .header("Authorization", bearer(db, &owner).await)
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"path":"trips/album"}"#))
            .unwrap();
        let (status, _, body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        assert!(root.join("trips/album/2024/a.jpg").exists());
        let moved = row(db, stor.id, "trips/album/2024/a.jpg").await.unwrap();
        assert_eq!(moved.id, child.id, "child keeps its id");
        assert_eq!(moved.hash, child.hash, "no re-hash needed");
        let moved_dir = row(db, stor.id, "trips/album").await.unwrap();
        assert_eq!(moved_dir.id, dir.id);
        assert_eq!(
            moved_dir.parent_id,
            row(db, stor.id, "trips").await.map(|r| r.id)
        );
        assert!(row(db, stor.id, "trips/album/2024").await.unwrap().notify);
        assert!(row(db, stor.id, "album").await.is_none());

        for s in [dir_share, child_share] {
            let kept = shared::Entity::find_by_id(s.id).one(db).await.unwrap();
            assert_eq!(kept.map(|k| k.path_id), Some(s.path_id), "share survives");
        }
        std::fs::remove_dir_all(root).ok();
    });
}

/// DAV MOVE goes through the same path: the share follows the file.
#[test]
fn dav_move_keeps_the_share() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "davmv", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let file = Storage::new(stor.clone())
            .put_bytes(db, "doc.txt", b"text")
            .await
            .unwrap();
        let s = share(db, file.id, owner.id).await;

        let app = byteburrow::web::routes().with_state(make_state(db.clone()));
        let req = Request::builder()
            .method("MOVE")
            .uri(format!("/dav/storage/{}/doc.txt", stor.id))
            .header("Authorization", bearer(db, &owner).await)
            .header(
                "Destination",
                format!("http://localhost/dav/storage/{}/docs/doc.txt", stor.id),
            )
            .body(Body::empty())
            .unwrap();
        let (status, _, body) = send(app, req).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let moved = row(db, stor.id, "docs/doc.txt").await.unwrap();
        assert_eq!(moved.id, file.id);
        let kept = shared::Entity::find_by_id(s.id).one(db).await.unwrap();
        assert!(kept.is_some());
        std::fs::remove_dir_all(root).ok();
    });
}

/// A body of `chunks` × 64 KiB, produced lazily chunk by chunk.
fn streamed_body(chunks: usize) -> (Body, Vec<u8>) {
    let chunk: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
    let mut hasher = Sha256::new();
    for _ in 0..chunks {
        hasher.update(&chunk);
    }
    let stream = futures_util::stream::iter(
        (0..chunks).map(move |_| Ok::<_, std::io::Error>(axum::body::Bytes::from(chunk.clone()))),
    );
    (Body::from_stream(stream), hasher.finalize().to_vec())
}

/// Uploads are streamed, never buffered whole: a 6 MiB body exceeds both
/// axum's 2 MiB buffered-body limit (REST) and the DAV gateway's 4 MiB XML
/// buffer, yet REST update and DAV PUT store it with its hash.
#[test]
fn uploads_are_streamed_and_hashed_while_writing() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "stream", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let auth = bearer(db, &owner).await;
        let app = byteburrow::web::routes().with_state(make_state(db.clone()));

        for (method, uri, expected) in [
            (
                "PUT",
                format!("/api/storage/{}/raw/big/rest.bin", stor.id),
                StatusCode::OK,
            ),
            (
                "PUT",
                format!("/dav/storage/{}/big/dav.bin", stor.id),
                StatusCode::CREATED,
            ),
        ] {
            let (body, hash) = streamed_body(96);
            let req = Request::builder()
                .method(method)
                .uri(&uri)
                .header("Authorization", &auth)
                .body(body)
                .unwrap();
            let (status, _, text) = send(app.clone(), req).await;
            assert_eq!(status, expected, "{uri}: {text}");
            let path = uri
                .rsplit_once("/big/")
                .map(|(_, f)| format!("big/{f}"))
                .unwrap();
            let r = row(db, stor.id, &path)
                .await
                .expect("row written with the file");
            assert_eq!(r.size, 96 * 64 * 1024);
            assert_eq!(
                r.hash.as_deref(),
                Some(hash.as_slice()),
                "hashed while writing"
            );
            // The content's processing is queued; no re-hash is needed.
            let rehash = task::Entity::find()
                .filter(task::Column::Kind.eq(queue::KIND_HASH))
                .filter(task::Column::ParamsKey.eq(r.id.to_string()))
                .one(db)
                .await
                .unwrap();
            assert!(rehash.is_none(), "uploads need no re-hash task");
        }
        // No temp file is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(root.join("big"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".byteburrow-upload-")
            })
            .collect();
        assert!(leftovers.is_empty());
        std::fs::remove_dir_all(root).ok();
    });
}

/// A copy carries the source hash (no re-hash task), and per-hash data is
/// deleted only when the last entry referencing the hash goes — by removal
/// or by overwriting with other content.
#[test]
fn gc_removes_per_hash_data_only_with_the_last_reference() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "gc", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());

        let content = format!("gc content {}", common::uniq());
        let a = storage
            .put_bytes(db, "a.txt", content.as_bytes())
            .await
            .unwrap();
        let hash = a.hash.clone().expect("hashed while writing");
        storage
            .copy(db, "a.txt", "copy/b.txt", false)
            .await
            .unwrap();
        let b = row(db, stor.id, "copy/b.txt").await.unwrap();
        assert_eq!(
            b.hash.as_deref(),
            Some(hash.as_slice()),
            "copy carries the hash"
        );

        meta::ActiveModel {
            hash: Set(hash.clone()),
            tags: Set(vec![]),
            keywords: Set(vec!["kept".into()]),
            custom: Set(serde_json::json!({})),
        }
        .insert(db)
        .await
        .unwrap();
        photo::ActiveModel {
            hash: Set(hash.clone()),
            latitude: Set(None),
            longitude: Set(None),
            date: Set(None),
            keywords: Set(vec![]),
            place: Set(None),
        }
        .insert(db)
        .await
        .unwrap();
        let tasks_of = |h: Vec<u8>| async move {
            task::Entity::find()
                .filter(task::Column::Hash.eq(h))
                .count(db)
                .await
                .unwrap()
        };
        assert_eq!(
            tasks_of(hash.clone()).await,
            1,
            "metadata queued once per hash"
        );

        // First reference goes: everything stays.
        storage.remove(db, "a.txt").await.unwrap();
        assert!(
            meta::Entity::find_by_id(hash.clone())
                .one(db)
                .await
                .unwrap()
                .is_some()
        );

        // Last reference is overwritten with other content: GC.
        storage
            .put_bytes(db, "copy/b.txt", b"different")
            .await
            .unwrap();
        assert!(
            meta::Entity::find_by_id(hash.clone())
                .one(db)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            photo::Entity::find_by_id(hash.clone())
                .one(db)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(tasks_of(hash.clone()).await, 0);

        // Removing a directory collects the content of its subtree too.
        let other = row(db, stor.id, "copy/b.txt").await.unwrap().hash.unwrap();
        storage.remove(db, "copy").await.unwrap();
        assert!(row(db, stor.id, "copy/b.txt").await.is_none());
        let still_referenced = entry::Entity::find()
            .filter(entry::Column::Hash.eq(other.clone()))
            .count(db)
            .await
            .unwrap();
        if still_referenced == 0 {
            assert_eq!(tasks_of(other).await, 0);
        }
        std::fs::remove_dir_all(root).ok();
    });
}
