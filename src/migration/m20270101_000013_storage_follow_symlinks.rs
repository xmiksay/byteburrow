//! `storage.follow_external_symlinks` (#103, ADR 0023): the admin-only,
//! off-by-default opt-in that lets a local storage follow symlinks leaving
//! its root, read and write. A bucket has no symlinks, so an S3 storage
//! never has it set.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &str = r#"
ALTER TABLE storage
    ADD COLUMN follow_external_symlinks boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT ck_storage_follow_local CHECK (backend <> 's3' OR NOT follow_external_symlinks);
"#;

const DOWN: &str = r#"
ALTER TABLE storage
    DROP CONSTRAINT IF EXISTS ck_storage_follow_local,
    DROP COLUMN IF EXISTS follow_external_symlinks;
"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(drop)
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(DOWN).await.map(drop)
    }
}
