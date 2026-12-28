//! Thumbnail presence (#119): one `thumbnail` row per content hash whose
//! WebP renditions (every size) core stored from a worker's result. Listings
//! join it instead of probing the filesystem per entry; garbage collection
//! deletes it with the files.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.create_table(
            Table::create()
                .table("thumbnail")
                .col(ColumnDef::new("hash").binary().not_null())
                .col(
                    ColumnDef::new("created_at")
                        .timestamp_with_time_zone()
                        .not_null()
                        .default(Expr::current_timestamp()),
                )
                .primary_key(Index::create().name("pk_thumbnail").col("hash"))
                .to_owned(),
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(Table::drop().table("thumbnail").if_exists().to_owned())
            .await
    }
}
