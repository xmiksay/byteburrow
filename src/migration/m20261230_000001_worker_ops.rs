//! `worker.ops`: the task kinds a worker announced in its last hello, so
//! core's runner defers a kind only to workers that actually run it (#118).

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
                    ColumnDef::new("ops")
                        .array(ColumnType::Text)
                        .not_null()
                        .default(Expr::cust("'{}'::text[]")),
                )
                .to_owned(),
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.alter_table(Table::alter().table("worker").drop_column("ops").to_owned())
            .await
    }
}
