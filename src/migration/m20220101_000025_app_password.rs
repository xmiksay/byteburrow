use sea_orm_migration::prelude::*;

/// Named per-device app passwords (ADR 0014): only the HMAC of the token is
/// stored (`token_hash`, unique — it is the lookup key on every request).
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(AppPassword::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(AppPassword::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(AppPassword::UserId).integer().not_null())
                    .col(ColumnDef::new(AppPassword::Name).text().not_null())
                    .col(
                        ColumnDef::new(AppPassword::TokenHash)
                            .text()
                            .not_null()
                            .unique_key(),
                    )
                    .col(
                        ColumnDef::new(AppPassword::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::current_timestamp()),
                    )
                    .col(ColumnDef::new(AppPassword::LastUsedAt).timestamp_with_time_zone())
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_app_password_user")
                            .from(AppPassword::Table, AppPassword::UserId)
                            .to(User::Table, User::Id)
                            .on_delete(ForeignKeyAction::Cascade)
                            .on_update(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_app_password_user_id")
                    .table(AppPassword::Table)
                    .col(AppPassword::UserId)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(AppPassword::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum AppPassword {
    Table,
    Id,
    UserId,
    Name,
    TokenHash,
    CreatedAt,
    LastUsedAt,
}

#[derive(DeriveIden)]
enum User {
    Table,
    Id,
}
