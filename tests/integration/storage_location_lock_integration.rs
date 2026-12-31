//! The storage-row lock on a local storage (#133, ADR 0021 amendment
//! 2026-12-31): a `path` change over REST (`PUT /api/storage/{id}`) waits
//! for a write in flight, a write that starts while the change holds the
//! row is refused with 409, and deleting a storage locks its row before its
//! entries, so it waits for a write in flight instead of deadlocking with
//! it. Waits are proven with `pg_blocking_pids` (`common::locks`).

use crate::common::locks::{backend_pid, own_pool, wait_blocked_by};
use crate::common::{bearer, full_app, make_storage, make_user, runtime, send, uniq};
use crate::s3_admin_integration::{admin, call};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{entry, storage};
use byteburrow::storage::{Storage, purge_storage};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, EntityTrait,
    QueryFilter, Statement, TransactionTrait,
};
use std::path::PathBuf;

async fn has_row(db: &DatabaseConnection, storage_id: uuid::Uuid, path: &str) -> bool {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
        .is_some()
}

async fn path_of(db: &DatabaseConnection, id: uuid::Uuid) -> String {
    storage::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("query storage")
        .expect("storage row")
        .path
}

/// A fresh empty directory to move a storage to.
fn new_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("byteburrow_loc_{}", uniq()));
    std::fs::create_dir_all(&dir).expect("create dir");
    dir
}

/// A transaction holding the write path's advisory lock of `path`.
async fn hold_path(
    db: &DatabaseConnection,
    storage_id: uuid::Uuid,
    path: &str,
) -> DatabaseTransaction {
    let txn = db.begin().await.expect("begin");
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 1))",
        [format!("{storage_id}:{path}").into()],
    ))
    .await
    .expect("advisory lock");
    txn
}

#[test]
fn a_local_path_change_waits_for_a_write_in_flight() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let owner = admin(db).await;
        let auth = bearer(db, &owner).await;
        let (model, root) = make_storage(db, &owner).await;
        let storage = Storage::new(model.clone());

        // The write stops at the lock of its path — inside its
        // transaction, the storage row already key-share locked.
        let hold = hold_path(db, model.id, "new.txt").await;
        let write = {
            let (storage, db) = (storage.clone(), db.clone());
            tokio::spawn(async move { storage.put_bytes(&db, "new.txt", b"bytes").await })
        };
        let writer = wait_blocked_by(db, backend_pid(&hold).await).await;

        let moved = new_dir();
        let change = {
            let (db, auth) = (db.clone(), auth.clone());
            let uri = format!("/api/storage/{}", model.id);
            let body = serde_json::json!({ "path": moved.to_string_lossy() });
            tokio::spawn(async move { call(&db, &auth, Method::PUT, &uri, body).await })
        };
        wait_blocked_by(db, writer).await;
        assert!(!change.is_finished(), "the change waits for the write");

        hold.commit().await.expect("release");
        write.await.expect("join").expect("the write lands");
        let (s, text) = change.await.expect("join");
        assert_eq!(s, StatusCode::OK, "{text}");
        assert_eq!(path_of(db, model.id).await, moved.to_string_lossy());
        assert_eq!(std::fs::read(root.join("new.txt")).expect("file"), b"bytes");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&moved);
    });
}

#[test]
fn a_write_during_a_local_path_change_is_refused() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let owner = admin(db).await;
        let auth = bearer(db, &owner).await;
        let (model, root) = make_storage(db, &owner).await;

        // The update stops at the foreign-key check of its new default
        // user — inside its transaction, the storage row held `FOR UPDATE`.
        let other = make_user(db, "locdef", "pw").await;
        let hold = db.begin().await.expect("begin");
        hold.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT 1 FROM \"user\" WHERE id = $1 FOR UPDATE",
            [other.id.into()],
        ))
        .await
        .expect("lock the user row");
        let moved = new_dir();
        let change = {
            let (db, auth) = (db.clone(), auth.clone());
            let uri = format!("/api/storage/{}", model.id);
            let body = serde_json::json!({
                "path": moved.to_string_lossy(),
                "default_user": other.id,
            });
            tokio::spawn(async move { call(&db, &auth, Method::PUT, &uri, body).await })
        };
        let updater = wait_blocked_by(db, backend_pid(&hold).await).await;

        let write = {
            let req = Request::builder()
                .method(Method::PUT)
                .uri(format!("/api/storage/{}/raw/late.txt", model.id))
                .header(header::AUTHORIZATION, auth.as_str())
                .body(Body::from("late"))
                .expect("request");
            tokio::spawn(send(full_app(db), req))
        };
        wait_blocked_by(db, updater).await;
        assert!(!write.is_finished(), "the write waits for the change");

        hold.commit().await.expect("release");
        let (s, text) = change.await.expect("join");
        assert_eq!(s, StatusCode::OK, "{text}");
        assert_eq!(path_of(db, model.id).await, moved.to_string_lossy());
        let (s, _, text) = write.await.expect("join");
        assert_eq!(s, StatusCode::CONFLICT, "refused, to be retried: {text}");
        assert!(text.contains("retry"), "{text}");
        assert!(!has_row(db, model.id, "late.txt").await);
        assert!(!root.join("late.txt").exists());
        assert!(!moved.join("late.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&moved);
    });
}

#[test]
fn deleting_a_storage_waits_for_a_write_in_flight() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let owner = make_user(db, "locdel", "pw").await;
        let (model, root) = make_storage(db, &owner).await;
        let storage = Storage::new(model.clone());
        storage.put_bytes(db, "old.txt", b"old").await.expect("old");

        let hold = hold_path(db, model.id, "new.txt").await;
        let write = {
            let (storage, db) = (storage.clone(), db.clone());
            tokio::spawn(async move { storage.put_bytes(&db, "new.txt", b"new").await })
        };
        let writer = wait_blocked_by(db, backend_pid(&hold).await).await;
        let purge = {
            let db = db.clone();
            tokio::spawn(async move { purge_storage(&db, model.id).await })
        };
        wait_blocked_by(db, writer).await;
        assert!(!purge.is_finished(), "the delete waits for the write");

        hold.commit().await.expect("release");
        write.await.expect("join").expect("the write lands first");
        assert!(purge.await.expect("join").expect("purge"), "deleted");
        assert!(!has_row(db, model.id, "old.txt").await);
        assert!(!has_row(db, model.id, "new.txt").await);
        let late = storage.put_bytes(db, "late.txt", b"late").await;
        assert!(late.is_err(), "a later write finds the storage gone");
        let _ = std::fs::remove_dir_all(&root);
    });
}
