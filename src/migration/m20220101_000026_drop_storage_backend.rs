use sea_orm_migration::prelude::*;

/// Drop the Nextcloud storage backend columns added by migration 000024
/// (issue #87, ADR 0008 rejected): storages are local-only again (ADR 0015).
///
/// `down` re-adds them with their original definitions; the dropped data
/// (remote credentials) is not restored.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for col in [
            Storage::RemotePassword,
            Storage::RemoteUsername,
            Storage::RemoteUrl,
            Storage::Backend,
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Storage::Table)
                        .drop_column(col)
                        .to_owned(),
                )
                .await?;
        }

        Ok(())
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
                    .to_owned(),
            )
            .await?;

        for col in [
            Storage::RemoteUrl,
            Storage::RemoteUsername,
            Storage::RemotePassword,
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Storage::Table)
                        .add_column(ColumnDef::new(col).text())
                        .to_owned(),
                )
                .await?;
        }

        Ok(())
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
