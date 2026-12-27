use sea_orm_migration::prelude::*;

/// Drop the Nextcloud storage backend columns added by migration 000024
/// (issue #87, ADR 0008 rejected): storages are local-only again (ADR 0015).
///
/// Any leftover remote storage (`backend <> 'local'`) is deleted first — it
/// has no local path and cannot be served once the columns are gone. Every
/// foreign key into `storage` cascades (`entry`, `dav_lock`, and `shared`
/// via `entry`), so the delete cannot be blocked; `meta`/`photo`/
/// `face_reference` are keyed by content hash and stay untouched.
///
/// `down` re-adds the columns with their original definitions; the deleted
/// storages and the dropped data (remote credentials) are not restored.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .exec_stmt(
                Query::delete()
                    .from_table(Storage::Table)
                    .and_where(Expr::col(Storage::Backend).ne("local"))
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(Storage::Table)
                    .drop_column(Storage::RemotePassword)
                    .drop_column(Storage::RemoteUsername)
                    .drop_column(Storage::RemoteUrl)
                    .drop_column(Storage::Backend)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Storage::Table)
                    .add_column(
                        ColumnDef::new(Storage::Backend)
                            .text()
                            .not_null()
                            .default("local"),
                    )
                    .add_column(ColumnDef::new(Storage::RemoteUrl).text())
                    .add_column(ColumnDef::new(Storage::RemoteUsername).text())
                    .add_column(ColumnDef::new(Storage::RemotePassword).text())
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum Storage {
    Table,
    Backend,
    RemoteUrl,
    RemoteUsername,
    RemotePassword,
}
