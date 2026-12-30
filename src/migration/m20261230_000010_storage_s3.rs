//! S3 storage backend (#97, ADR 0021): `storage.backend` (`local` | `s3`)
//! and the S3 connection settings. `s3_secret_access_key` holds only
//! ChaCha20-Poly1305 ciphertext bound to the row and column (ADR 0009 `v2:`);
//! the plaintext never reaches the database. A local storage leaves every
//! `s3_*` column `NULL`; an S3 storage sets all of them (`path` is empty).

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &str = r#"
ALTER TABLE storage
    ADD COLUMN backend text NOT NULL DEFAULT 'local',
    ADD COLUMN s3_endpoint text,
    ADD COLUMN s3_bucket text,
    ADD COLUMN s3_prefix text,
    ADD COLUMN s3_region text,
    ADD COLUMN s3_access_key text,
    ADD COLUMN s3_secret_access_key text,
    ADD CONSTRAINT ck_storage_backend CHECK (backend IN ('local', 's3')),
    ADD CONSTRAINT ck_storage_s3 CHECK (
        backend <> 's3' OR (
            s3_endpoint IS NOT NULL AND s3_bucket IS NOT NULL
            AND s3_prefix IS NOT NULL AND s3_region IS NOT NULL
            AND s3_access_key IS NOT NULL AND s3_secret_access_key IS NOT NULL
        )
    );
"#;

const DOWN: &str = r#"
ALTER TABLE storage
    DROP CONSTRAINT IF EXISTS ck_storage_s3,
    DROP CONSTRAINT IF EXISTS ck_storage_backend,
    DROP COLUMN IF EXISTS s3_secret_access_key,
    DROP COLUMN IF EXISTS s3_access_key,
    DROP COLUMN IF EXISTS s3_region,
    DROP COLUMN IF EXISTS s3_prefix,
    DROP COLUMN IF EXISTS s3_bucket,
    DROP COLUMN IF EXISTS s3_endpoint,
    DROP COLUMN IF EXISTS backend;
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
