//! Worker credentials and task ownership (#118, ADR 0010 decision 7):
//! table `worker` (keyed token hash like `app_password`; `ops`, the task
//! kinds it announced in its last hello, so core's runner defers a kind
//! only to workers that run it) and `task.worker_id`, the worker holding a
//! task's lease.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.create_table(
            Table::create()
                .table("worker")
                .col(ColumnDef::new("id").uuid().not_null())
                .col(ColumnDef::new("name").text().not_null())
                .col(ColumnDef::new("token_hash").text().not_null())
                .col(
                    ColumnDef::new("created_at")
                        .timestamp_with_time_zone()
                        .not_null()
                        .default(Expr::current_timestamp()),
                )
                .col(ColumnDef::new("last_seen_at").timestamp_with_time_zone())
                .col(ColumnDef::new("created_by").uuid())
                .col(
                    ColumnDef::new("ops")
                        .array(ColumnType::Text)
                        .not_null()
                        .default(Expr::cust("'{}'::text[]")),
                )
                .primary_key(Index::create().name("pk_worker").col("id"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_worker_created_by")
                        .from("worker", "created_by")
                        .to("user", "id")
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
        index(m, "worker", "name", true).await?;
        index(m, "worker", "token_hash", true).await?;
        index(m, "worker", "created_by", false).await?;

        m.alter_table(
            Table::alter()
                .table("task")
                .add_column(ColumnDef::new("worker_id").uuid())
                .add_foreign_key(
                    TableForeignKey::new()
                        .name("fk_task_worker_id")
                        .from_tbl("task")
                        .from_col("worker_id")
                        .to_tbl("worker")
                        .to_col("id")
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
        index(m, "task", "worker_id", false).await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.alter_table(
            Table::alter()
                .table("task")
                .drop_foreign_key("fk_task_worker_id")
                .drop_column("worker_id")
                .to_owned(),
        )
        .await?;
        m.drop_table(Table::drop().table("worker").if_exists().to_owned())
            .await
    }
}

/// `idx_<table>_<col>` (or `uq_…` when `unique`), like the baseline's.
async fn index(
    m: &SchemaManager<'_>,
    table: &'static str,
    col: &'static str,
    unique: bool,
) -> Result<(), DbErr> {
    let prefix = if unique { "uq" } else { "idx" };
    let mut idx = Index::create();
    idx.name(format!("{prefix}_{table}_{col}"))
        .table(table)
        .col(col);
    if unique {
        idx.unique();
    }
    m.create_index(idx).await
}
