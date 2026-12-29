//! Drop `photo.keywords` (#121): nothing ever wrote it. Keywords live in
//! `meta.keywords` (the `analyze` op's LLM), which the photo API reads.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.alter_table(
            Table::alter()
                .table("photo")
                .drop_column("keywords")
                .to_owned(),
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.alter_table(
            Table::alter()
                .table("photo")
                .add_column(
                    ColumnDef::new("keywords")
                        .array(ColumnType::Text)
                        .not_null()
                        .default(Expr::cust("'{}'::text[]")),
                )
                .to_owned(),
        )
        .await
    }
}
