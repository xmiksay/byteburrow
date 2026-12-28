//! Migration 000026 (issue #87): after all migrations the `storage` table no
//! longer carries the Nextcloud-era backend/credential columns, and a local
//! storage row still round-trips through the entity.
//!
//! Requires `DATABASE_URL` (see `auth_integration.rs`).

use crate::common;

use byteburrow::entity::storage;
use sea_orm::EntityTrait;
use sea_orm_migration::SchemaManager;

#[test]
fn storage_backend_columns_are_dropped() {
    common::runtime().block_on(async {
        let db = common::test_db().await;
        let manager = SchemaManager::new(db);
        for col in [
            "backend",
            "remote_url",
            "remote_username",
            "remote_password",
        ] {
            assert!(
                !manager
                    .has_column("storage", col)
                    .await
                    .expect("has_column"),
                "storage.{col} must be dropped"
            );
        }
        for col in ["path", "ignore_patterns"] {
            assert!(
                manager
                    .has_column("storage", col)
                    .await
                    .expect("has_column"),
                "storage.{col} must remain"
            );
        }

        let owner = common::make_user(db, "schema", "pw").await;
        let (stor, root) = common::make_storage(db, &owner).await;
        let found = storage::Entity::find_by_id(stor.id)
            .one(db)
            .await
            .expect("query storage")
            .expect("storage row exists");
        assert_eq!(found, stor);
        let _ = std::fs::remove_dir_all(root);
    });
}
