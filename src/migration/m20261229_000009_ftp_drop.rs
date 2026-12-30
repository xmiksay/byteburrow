//! FTP drops (#96, ADR 0018): table `ftp_drop`, an upload-only credential
//! bound to one folder of one storage. `name` is the FTP username (unique);
//! the password is stored as its keyed hash like an app password's. A drop
//! goes with its owner or its storage.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.create_table(
            Table::create()
                .table("ftp_drop")
                .col(ColumnDef::new("id").uuid().not_null())
                .col(ColumnDef::new("user_id").uuid().not_null())
                .col(ColumnDef::new("storage_id").uuid().not_null())
                .col(ColumnDef::new("folder").text().not_null())
                .col(ColumnDef::new("name").text().not_null())
                .col(ColumnDef::new("password_hash").text().not_null())
                .col(
                    ColumnDef::new("created_at")
                        .timestamp_with_time_zone()
                        .not_null()
                        .default(Expr::current_timestamp()),
                )
                .col(ColumnDef::new("last_used_at").timestamp_with_time_zone())
                .primary_key(Index::create().name("pk_ftp_drop").col("id"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_ftp_drop_user_id")
                        .from("ftp_drop", "user_id")
                        .to("user", "id")
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_ftp_drop_storage_id")
                        .from("ftp_drop", "storage_id")
                        .to("storage", "id")
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
        for (col, unique) in [
            ("name", true),
            ("password_hash", true),
            ("user_id", false),
            ("storage_id", false),
        ] {
            let prefix = if unique { "uq" } else { "idx" };
            let mut idx = Index::create();
            idx.name(format!("{prefix}_ftp_drop_{col}"))
                .table("ftp_drop")
                .col(col);
            if unique {
                idx.unique();
            }
            m.create_index(idx).await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.drop_table(Table::drop().table("ftp_drop").if_exists().to_owned())
            .await
    }
}
