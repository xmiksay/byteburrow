use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

mod m20261228_000001_baseline;
mod m20261228_000002_worker;
mod m20261228_000003_thumbnail;
mod m20261228_000004_entry_content_type;
mod m20261228_000005_face;
mod m20261229_000006_drop_photo_keywords;
mod m20261229_000007_meta_custom_index;
mod m20261229_000008_meta_keywords_fts;
mod m20261229_000009_ftp_drop;
mod m20261230_000010_storage_s3;
mod m20261230_000011_dlna_media;
mod m20261231_000012_worker_thumbnail_types;
mod m20270101_000013_storage_follow_symlinks;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261228_000001_baseline::Migration),
            Box::new(m20261228_000002_worker::Migration),
            Box::new(m20261228_000003_thumbnail::Migration),
            Box::new(m20261228_000004_entry_content_type::Migration),
            Box::new(m20261228_000005_face::Migration),
            Box::new(m20261229_000006_drop_photo_keywords::Migration),
            Box::new(m20261229_000007_meta_custom_index::Migration),
            Box::new(m20261229_000008_meta_keywords_fts::Migration),
            Box::new(m20261229_000009_ftp_drop::Migration),
            Box::new(m20261230_000010_storage_s3::Migration),
            Box::new(m20261230_000011_dlna_media::Migration),
            Box::new(m20261231_000012_worker_thumbnail_types::Migration),
            Box::new(m20270101_000013_storage_follow_symlinks::Migration),
        ]
    }
}

/// Refuse a database built by the incremental migrations the baseline
/// replaced (#93): SeaORM would otherwise fail with a bare "migration file
/// ... is missing". Every old version sorts before the baseline's, every
/// later one after it. Run before `up`/`down`/`status`; `fresh` (and
/// `fixtures`) is the way out, so it is not guarded.
pub async fn ensure_not_pre_baseline(db: &impl ConnectionTrait) -> Result<(), DbErr> {
    let row = db
        .query_one_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT to_regclass('seaql_migrations') IS NOT NULL AS v",
        ))
        .await?;
    let has_table = match row {
        Some(row) => row.try_get::<bool>("", "v")?,
        None => false,
    };
    if !has_table {
        return Ok(());
    }
    let legacy = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT 1 AS v FROM seaql_migrations WHERE version < $1 LIMIT 1",
            [m20261228_000001_baseline::Migration.name().into()],
        ))
        .await?;
    if legacy.is_some() {
        return Err(DbErr::Migration(
            "pre-#93 schema: this database was built by the old migration chain, \
             which the baseline replaced without an upgrade path; recreate it \
             (`byteburrow fixtures --yes` or `byteburrow migrate fresh --yes`)"
                .into(),
        ));
    }
    Ok(())
}
