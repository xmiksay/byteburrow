//! `idx_meta_custom` (#121): a GIN index on `meta.custom` (`jsonb_path_ops`)
//! for the photo listing's `?color=` filter (`custom @> {"colors": [...]}`),
//! which would otherwise scan every `meta` row. The `?keyword=` filter is a
//! substring match over `meta.keywords`, which no plain index serves
//! (`pg_trgm` is not worth an extension at personal scale): it stays a
//! sequential scan of `meta` on purpose.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared(
                "CREATE INDEX idx_meta_custom ON meta USING gin (custom jsonb_path_ops)",
            )
            .await
            .map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_index(
            Index::drop()
                .name("idx_meta_custom")
                .table("meta")
                .to_owned(),
        )
        .await
    }
}
