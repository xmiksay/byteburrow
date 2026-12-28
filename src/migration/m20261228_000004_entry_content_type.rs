//! `entry.content_type` (#119): a file's content type, detected once at
//! write time from its name and leading bytes (`storage::detect`) and read
//! by listings, DAV, the index and thumbnail queueing. `NULL` for a
//! directory and for a file whose bytes were never read (readers then show
//! a display-only hint by its name, never stored).

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.alter_table(
            Table::alter()
                .table("entry")
                .add_column(ColumnDef::new("content_type").text().null())
                .to_owned(),
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.alter_table(
            Table::alter()
                .table("entry")
                .drop_column("content_type")
                .to_owned(),
        )
        .await
    }
}
