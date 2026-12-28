//! Integration tests for re-hashing files changed outside ByteBurrow
//! (`Storage::reconcile_path` + the `hash` task, `Storage::rehash_entry`):
//! a not-yet-hashed entry (nullable `hash` is `NULL`) is hashed without
//! panicking (regression for issue #4), an unchanged file is not re-hashed,
//! and an external rewrite is detected by size + mtime.
//!
//! Shares the process-lifetime runtime/DB setup pattern with the other
//! `*_integration.rs` tests (see `storage_access_integration.rs`).

use crate::common;
use common::{runtime, test_db};
use uuid::Uuid;

use byteburrow::entity::{entry, group, storage, user};
use byteburrow::storage::{Reconciled, Storage};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Unique suffix so parallel tests don't collide on unique columns.
fn uniq() -> u32 {
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

async fn make_user(db: &DatabaseConnection) -> user::Model {
    let name = format!("hash_user_{}", uniq());
    user::ActiveModel {
        name: Set(name.clone()),
        description: Set(None),
        username: Set(name),
        password: Set("x".to_string()),
        enabled: Set(true),
        admin: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert user")
}

async fn make_group(db: &DatabaseConnection) -> group::Model {
    group::ActiveModel {
        name: Set(format!("hash_group_{}", uniq())),
        description: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert group")
}

/// A `Storage` rooted at a fresh temp directory holding one file `data.txt`.
async fn make_storage(db: &DatabaseConnection) -> (Storage, std::path::PathBuf) {
    let owner = make_user(db).await;
    let grp = make_group(db).await;

    let root = std::env::temp_dir().join(format!(
        "byteburrow_hash_test_{}_{}",
        std::process::id(),
        uniq()
    ));
    tokio::fs::create_dir_all(&root).await.unwrap();
    tokio::fs::write(root.join("data.txt"), b"hello byteburrow")
        .await
        .unwrap();

    let model = storage::ActiveModel {
        name: Set(format!("hash_storage_{}", uniq())),
        description: Set(None),
        path: Set(root.to_string_lossy().into_owned()),
        default_user: Set(owner.id),
        default_group: Set(grp.id),
        ignore_patterns: Set(String::new()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert storage");

    (Storage::new(model), root)
}

async fn reload(db: &DatabaseConnection, id: Uuid) -> entry::Model {
    entry::Entity::find()
        .filter(entry::Column::Id.eq(id))
        .one(db)
        .await
        .expect("query")
        .expect("row exists")
}

/// A tracked-but-unhashed row (NULL hash) is hashed by the `hash` task; a
/// following reconcile of the unchanged file is a no-op.
#[test]
fn rehash_fills_null_hash_then_unchanged_file_is_skipped() {
    runtime().block_on(async {
        let db = test_db().await;
        let (storage, _root) = make_storage(db).await;

        let (outcome, row) = storage
            .reconcile_path(db, "data.txt")
            .await
            .expect("reconcile");
        let created = row.expect("row");
        assert_eq!(outcome, Reconciled::Created);
        assert!(created.hash.is_none(), "precondition: hash starts NULL");

        Storage::rehash_entry(db, created.id)
            .await
            .expect("hashing a NULL-hash row must not panic");
        let hashed = reload(db, created.id).await;
        let expected = Sha256::digest(b"hello byteburrow").to_vec();
        assert_eq!(hashed.hash.as_deref(), Some(expected.as_slice()));

        let (outcome, _) = storage.reconcile_path(db, "data.txt").await.unwrap();
        assert_eq!(outcome, Reconciled::Unchanged);
    });
}

/// An external rewrite (different size) is detected and re-hashed; the
/// entry keeps its id.
#[test]
fn external_rewrite_is_detected_and_rehashed() {
    runtime().block_on(async {
        let db = test_db().await;
        let (storage, root) = make_storage(db).await;
        let row = storage.ensure_entry(db, "data.txt").await.expect("track");
        Storage::rehash_entry(db, row.id).await.expect("hash");

        tokio::fs::write(root.join("data.txt"), b"rewritten outside ByteBurrow")
            .await
            .unwrap();
        let (outcome, _) = storage.reconcile_path(db, "data.txt").await.unwrap();
        assert_eq!(outcome, Reconciled::Changed);

        Storage::rehash_entry(db, row.id).await.expect("rehash");
        let hashed = reload(db, row.id).await;
        assert_eq!(
            hashed.hash,
            Some(Sha256::digest(b"rewritten outside ByteBurrow").to_vec())
        );
        assert_eq!(hashed.size, 28);
    });
}
