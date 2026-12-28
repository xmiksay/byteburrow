//! Ordering guarantees of the single write path (issue #89, review round 2):
//! a stale row at a rename destination does not strand the moved file, a
//! subtree delete and puts under it do not deadlock, re-scanning an unhashed
//! file does not reset its failing re-hash task, and a scan racing a rename
//! does not drop the moved row.

use crate::common;

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use byteburrow::entity::{entry, shared, task};
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use chrono::Utc;
use common::{bearer, make_state, make_storage, make_user, runtime, send, test_db};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    Set,
};

async fn rows_at(db: &DatabaseConnection, storage_id: i32, path: &str) -> Vec<entry::Model> {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .all(db)
        .await
        .expect("query entry")
}

async fn rehash_task(db: &DatabaseConnection, entry_id: i32) -> Option<task::Model> {
    task::Entity::find()
        .filter(task::Column::Kind.eq(queue::KIND_HASH))
        .filter(task::Column::ParamsKey.eq(entry_id.to_string()))
        .one(db)
        .await
        .expect("query task")
}

/// A file deleted outside ByteBurrow (no inotify) leaves its row behind.
/// Renaming another file onto that path over REST succeeds: the stale row
/// goes, the moved row keeps its id and share, and the disk matches.
#[test]
fn stale_row_at_destination_does_not_block_a_rename() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "stale", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());
        let moved = storage.put_bytes(db, "a.txt", b"moving").await.unwrap();
        let gone = storage.put_bytes(db, "b.txt", b"deleted").await.unwrap();
        std::fs::remove_file(root.join("b.txt")).unwrap();
        let s = shared::ActiveModel {
            path_id: Set(moved.id),
            owner_id: Set(owner.id),
            token: Set(None),
            can_write: Set(false),
            user_ids: Set(vec![]),
            group_ids: Set(vec![]),
            expires_at: Set(None),
            created_at: Set(Utc::now().naive_utc()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();

        let app = byteburrow::web::routes().with_state(make_state(db.clone()));
        let req = Request::builder()
            .method("PATCH")
            .uri(format!("/api/storage/{}/entries?path=a.txt", stor.id))
            .header("Authorization", bearer(db, &owner).await)
            .header("Content-Type", "application/json")
            .body(Body::from(r#"{"path":"b.txt"}"#))
            .unwrap();
        let (status, _, body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"moving");
        assert!(!root.join("a.txt").exists());
        let at_b = rows_at(db, stor.id, "b.txt").await;
        assert_eq!(at_b.len(), 1);
        assert_eq!(at_b[0].id, moved.id, "the moved row keeps its id");
        assert!(rows_at(db, stor.id, "a.txt").await.is_empty());
        assert!(
            entry::Entity::find_by_id(gone.id)
                .one(db)
                .await
                .unwrap()
                .is_none(),
            "the stale row is gone"
        );
        let kept = shared::Entity::find_by_id(s.id).one(db).await.unwrap();
        assert_eq!(kept.map(|k| k.path_id), Some(moved.id), "share survives");
        std::fs::remove_dir_all(root).ok();
    });
}

/// Removing a directory while files under it are overwritten: no operation
/// fails with a database error (a deadlock would).
#[test]
fn concurrent_remove_and_puts_do_not_deadlock() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "rmput", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Arc::new(Storage::new(stor.clone()));

        for round in 0..8 {
            for i in 0..6 {
                storage
                    .put_bytes(
                        db,
                        &format!("x/sub/f{i}"),
                        format!("old {round}").as_bytes(),
                    )
                    .await
                    .unwrap();
            }
            let mut ops = tokio::task::JoinSet::new();
            let (s, d) = (storage.clone(), db.clone());
            ops.spawn(async move { s.remove(&d, "x").await.map(|_| ()) });
            for i in 0..6 {
                let (s, d) = (storage.clone(), db.clone());
                ops.spawn(async move {
                    let body = format!("new {round} {i}");
                    s.put_bytes(&d, &format!("x/sub/f{i}"), body.as_bytes())
                        .await
                        .map(|_| ())
                });
            }
            while let Some(r) = ops.join_next().await {
                match r.expect("join") {
                    Ok(()) => {}
                    // The filesystem side may lose a race (a put's temp
                    // file appearing in a directory being removed); only a
                    // database error would be a bug.
                    Err(byteburrow::storage::WriteError::Io(_)) => {}
                    Err(e) => panic!("round {round}: {e}"),
                }
            }
        }
        std::fs::remove_dir_all(root).ok();
    });
}

/// A re-scan of an unhashed file whose re-hash keeps failing neither resets
/// the task's attempts nor its error; a changed file does re-arm it.
#[test]
fn rescan_keeps_a_failing_rehash_task_until_the_file_changes() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "rearm", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());
        let file = root.join("locked.bin");
        std::fs::write(&file, b"locked").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(
            std::fs::read(&file).is_err(),
            "precondition: reading the file fails"
        );
        let row = storage.ensure_entry(db, "locked.bin").await.unwrap();
        let task = rehash_task(db, row.id).await.expect("re-hash queued");

        // Simulate one failed attempt with a retry far in the future.
        let claimed = task::ActiveModel {
            id: Set(task.id),
            status: Set("pending".into()),
            attempts: Set(3),
            last_error: Set(Some("permission denied".into())),
            next_attempt_at: Set((Utc::now() + chrono::Duration::hours(1)).into()),
            ..Default::default()
        };
        claimed.update(db).await.unwrap();

        storage.scan(db, "").await.unwrap();
        let after = rehash_task(db, row.id).await.unwrap();
        assert_eq!(after.attempts, 3, "attempts not reset: {after:?}");
        assert_eq!(after.last_error.as_deref(), Some("permission denied"));

        // The file changes: the task is re-armed for the new content.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(&file, b"locked and longer").unwrap();
        storage.scan(db, "").await.unwrap();
        let rearmed = rehash_task(db, row.id).await.unwrap();
        assert_eq!(rearmed.attempts, 0, "{rearmed:?}");
        assert!(rearmed.last_error.is_none());
        std::fs::remove_dir_all(root).ok();
    });
}

/// Scans racing renames into the scanned directory never drop the moved
/// row (it is re-checked under its lock before being forgotten).
#[test]
fn scan_racing_a_rename_keeps_the_moved_row() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "scanrace", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Arc::new(Storage::new(stor.clone()));
        std::fs::create_dir_all(root.join("dst")).unwrap();
        let mut ids = Vec::new();
        for i in 0..12 {
            ids.push(
                storage
                    .put_bytes(db, &format!("src/f{i}"), b"x")
                    .await
                    .unwrap()
                    .id,
            );
        }
        let (s, d) = (storage.clone(), db.clone());
        let scans = tokio::spawn(async move {
            for _ in 0..12 {
                s.scan(&d, "dst").await.unwrap();
            }
        });
        for i in 0..12 {
            storage
                .rename(db, &format!("src/f{i}"), &format!("dst/f{i}"), false)
                .await
                .unwrap();
        }
        scans.await.unwrap();
        for (i, id) in ids.iter().enumerate() {
            let rows = rows_at(db, stor.id, &format!("dst/f{i}")).await;
            assert_eq!(rows.len(), 1, "dst/f{i} has its row");
            assert_eq!(rows[0].id, *id, "dst/f{i} kept its id");
        }
        let count = entry::Entity::find()
            .filter(entry::Column::StorageId.eq(stor.id))
            .count(db)
            .await
            .unwrap();
        assert_eq!(count, 2 + 12, "src, dst and the files");
        std::fs::remove_dir_all(root).ok();
    });
}
