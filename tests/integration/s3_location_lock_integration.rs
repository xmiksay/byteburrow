//! The storage-row lock (#133, ADR 0021 amendment 2026-12-31): every write
//! takes `FOR KEY SHARE` on its storage's row, the storage update `FOR
//! UPDATE` with the "bucket and prefix are kept while there are files"
//! check in the same transaction. A location change waits for a write in
//! flight (and then refuses, the write's file being there), a write waits
//! for a location change in flight (and then is refused with 409, its
//! handle naming the old location), writes never wait for each other, and
//! an update that keeps the location (`FOR NO KEY UPDATE`) never waits for
//! a write. Waits are proven by polling `pg_blocking_pids`
//! (`common::locks`), never by sleeps. Every write path takes the lock:
//! `storage_write_lock_integration.rs`.

use crate::common::locks::{backend_pid, own_pool, wait_blocked_by};
use crate::common::s3::FakeS3;
use crate::common::{bearer, full_app, runtime, send};
use crate::s3_admin_integration::{admin, call};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{entry, storage};
use byteburrow::storage::Storage;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    Statement, TransactionTrait,
};
use std::time::Duration;

async fn has_row(db: &DatabaseConnection, storage_id: uuid::Uuid, path: &str) -> bool {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
        .is_some()
}

async fn prefix_of(db: &DatabaseConnection, id: uuid::Uuid) -> Option<String> {
    storage::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("query storage")
        .expect("storage row")
        .s3_prefix
}

/// A transaction holding the advisory lock `key` (seed `seed`).
async fn hold_advisory(
    db: &DatabaseConnection,
    key: String,
    seed: i32,
) -> sea_orm::DatabaseTransaction {
    let txn = db.begin().await.expect("begin");
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_advisory_xact_lock(hashtextextended($1, $2))",
        [key.into(), i64::from(seed).into()],
    ))
    .await
    .expect("advisory lock");
    txn
}

#[test]
fn a_location_change_waits_for_a_write_in_flight_and_sees_its_file() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let s3 = FakeS3::start().await;
        let owner = admin(db).await;
        let auth = bearer(db, &owner).await;
        let model = s3.make_storage(db, &owner, "loc-a").await;
        let storage = Storage::open(model.clone(), db);

        // The write stops at the lock of its new path — inside its
        // transaction, the storage row already key-share locked.
        let hold = hold_advisory(db, format!("{}:new.txt", model.id), 1).await;
        let write = {
            let (storage, db) = (storage.clone(), db.clone());
            tokio::spawn(async move { storage.put_bytes(&db, "new.txt", b"bytes").await })
        };
        let writer = wait_blocked_by(db, backend_pid(&hold).await).await;

        // The storage was empty: only the lock stops the change now.
        let change = {
            let (db, auth) = (db.clone(), auth.clone());
            let uri = format!("/api/storage/{}", model.id);
            let body = serde_json::json!({ "s3": s3.request_json("loc-a2") });
            tokio::spawn(async move { call(&db, &auth, Method::PUT, &uri, body).await })
        };
        wait_blocked_by(db, writer).await;
        assert!(!change.is_finished(), "the change waits for the write");

        hold.commit().await.expect("release");
        write.await.expect("join").expect("the write lands");
        let (s, text) = change.await.expect("join");
        assert_eq!(s, StatusCode::CONFLICT, "{text}");
        assert_eq!(prefix_of(db, model.id).await.as_deref(), Some("loc-a"));
        assert_eq!(s3.object("loc-a/new.txt").as_deref(), Some(&b"bytes"[..]));
    });
}

#[test]
fn a_write_waits_for_a_location_change_in_flight_and_is_refused() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let s3 = FakeS3::start().await;
        let owner = admin(db).await;
        let auth = bearer(db, &owner).await;
        let model = s3.make_storage(db, &owner, "loc-b").await;

        // The update stops at the bucket's lock — inside its transaction,
        // the storage row already locked `FOR UPDATE`.
        let key = byteburrow::web::storage::s3::bucket_lock_key(&s3.bucket);
        let hold = hold_advisory(db, key, 2).await;
        let change = {
            let (db, auth) = (db.clone(), auth.clone());
            let uri = format!("/api/storage/{}", model.id);
            let body = serde_json::json!({ "s3": s3.request_json("loc-b2") });
            tokio::spawn(async move { call(&db, &auth, Method::PUT, &uri, body).await })
        };
        let updater = wait_blocked_by(db, backend_pid(&hold).await).await;

        // Over REST: the handler opens the storage (the old prefix) and
        // stages the upload before its transaction waits.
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
        assert_eq!(prefix_of(db, model.id).await.as_deref(), Some("loc-b2"));
        let (s, _, text) = write.await.expect("join");
        assert_eq!(s, StatusCode::CONFLICT, "refused, to be retried: {text}");
        assert!(text.contains("retry"), "{text}");
        assert!(!has_row(db, model.id, "late.txt").await);
        assert!(s3.object("loc-b/late.txt").is_none());
        assert!(s3.object("loc-b2/late.txt").is_none());
        assert!(s3.no_open_uploads().await, "the staged upload is aborted");
    });
}

#[test]
fn writes_never_wait_for_each_other_on_the_storage_row() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let s3 = FakeS3::start().await;
        let owner = admin(db).await;
        let model = s3.make_storage(db, &owner, "loc-c").await;
        let storage = Storage::open(model.clone(), db);

        // What every write in flight holds.
        let other = db.begin().await.expect("begin");
        other
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT 1 FROM storage WHERE id = $1 FOR KEY SHARE",
                [model.id.into()],
            ))
            .await
            .expect("key share");
        let put = storage.put_bytes(db, "d/free.txt", b"free");
        tokio::time::timeout(Duration::from_secs(30), put)
            .await
            .expect("not blocked by another writer")
            .expect("put");
        let mkdir = storage.mkdir(db, "e");
        tokio::time::timeout(Duration::from_secs(30), mkdir)
            .await
            .expect("not blocked by another writer")
            .expect("mkdir");
        other.commit().await.expect("release");
        assert!(has_row(db, model.id, "d/free.txt").await);
    });
}

#[test]
fn an_update_that_keeps_the_location_never_waits_for_a_write() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let s3 = FakeS3::start().await;
        let owner = admin(db).await;
        let auth = bearer(db, &owner).await;
        let model = s3.make_storage(db, &owner, "loc-d").await;
        let uri = format!("/api/storage/{}", model.id);

        // What a write in flight holds.
        let write = db.begin().await.expect("begin");
        write
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT 1 FROM storage WHERE id = $1 FOR KEY SHARE",
                [model.id.into()],
            ))
            .await
            .expect("key share");
        let body = serde_json::json!({ "description": "renamed", "dlna": true });
        let edit = call(db, &auth, Method::PUT, &uri, body);
        let (s, text) = tokio::time::timeout(Duration::from_secs(30), edit)
            .await
            .expect("not blocked by the write");
        assert_eq!(s, StatusCode::OK, "{text}");
        // Same bucket and prefix: still no location change.
        let body = serde_json::json!({ "s3": s3.request_json("loc-d") });
        let same = call(db, &auth, Method::PUT, &uri, body);
        let (s, text) = tokio::time::timeout(Duration::from_secs(30), same)
            .await
            .expect("not blocked by the write");
        assert_eq!(s, StatusCode::OK, "{text}");

        // A location change does wait for it.
        let change = {
            let (db, auth, uri) = (db.clone(), auth.clone(), uri.clone());
            let body = serde_json::json!({ "s3": s3.request_json("loc-d2") });
            tokio::spawn(async move { call(&db, &auth, Method::PUT, &uri, body).await })
        };
        wait_blocked_by(db, backend_pid(&write).await).await;
        write.commit().await.expect("release");
        let (s, text) = change.await.expect("join");
        assert_eq!(s, StatusCode::OK, "{text}");
        assert_eq!(prefix_of(db, model.id).await.as_deref(), Some("loc-d2"));
    });
}
