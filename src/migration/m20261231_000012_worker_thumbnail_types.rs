//! `worker.thumbnail_types` (#124, ADR 0010): the content types (patterns —
//! `image/png`, `audio/*`) a worker's `thumbnails` op announced in its
//! last hello. Their union over the recently seen workers decides which
//! content core queues `thumbnails` for, also while no worker is connected
//! (`job::thumbnail_types`).

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.alter_table(
            Table::alter()
                .table("worker")
                .add_column(
                    ColumnDef::new("thumbnail_types")
                        .array(ColumnType::Text)
                        .not_null()
                        .default(Expr::cust("'{}'::text[]")),
                )
                .to_owned(),
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.alter_table(
            Table::alter()
                .table("worker")
                .drop_column("thumbnail_types")
                .to_owned(),
        )
        .await
    }
}
