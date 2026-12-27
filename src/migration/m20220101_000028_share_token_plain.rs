use sea_orm_migration::prelude::*;

/// Share tokens are stored plain (ADR 0016): a token identifies its share —
/// a capability link the owner hands out and can revoke — so the owner can
/// read the link back at any time. Lookups are plain equality, so the column
/// gets a unique index (NULL — no public link — may repeat).
///
/// The keyed hashes stored so far cannot be turned back into links: they are
/// cleared, which ends those public links (the shares themselves stay; the
/// owner re-enables the link to get a new one). `down` only drops the index.
#[derive(DeriveMigrationName)]
pub struct Migration;

const INDEX: &str = "idx_shared_token";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .exec_stmt(
                Query::update()
                    .table(Shared::Table)
                    .value(Shared::Token, Option::<String>::None)
                    .and_where(Expr::col(Shared::Token).is_not_null())
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name(INDEX)
                    .table(Shared::Table)
                    .col(Shared::Token)
                    .unique()
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_index(Index::drop().name(INDEX).table(Shared::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum Shared {
    Table,
    Token,
}
