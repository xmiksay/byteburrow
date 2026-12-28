//! Users, groups, memberships, session tokens and app passwords.

use super::{created_at, fk, index, keyed, table, timestamptz};
use sea_orm_migration::prelude::*;

pub(super) async fn up(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.create_table(
        table("user")
            .col(ColumnDef::new("name").text().not_null())
            .col(ColumnDef::new("description").text())
            .col(ColumnDef::new("username").text().not_null())
            .col(ColumnDef::new("password").text().not_null())
            .col(ColumnDef::new("enabled").boolean().not_null().default(true))
            .col(ColumnDef::new("admin").boolean().not_null().default(false))
            .to_owned(),
    )
    .await?;
    // Name uniqueness (users, groups, storages, tags) is enforced by the
    // handlers, not the schema; the index serves the login lookup.
    index(m, "user", &["username"], false).await?;

    m.create_table(
        table("group")
            .col(ColumnDef::new("name").text().not_null())
            .col(ColumnDef::new("description").text())
            .to_owned(),
    )
    .await?;

    m.create_table(
        table("group_user")
            .col(ColumnDef::new("user_id").uuid().not_null())
            .col(ColumnDef::new("group_id").uuid().not_null())
            .col(ColumnDef::new("admin").boolean().not_null().default(false))
            .foreign_key(&mut fk(
                "group_user",
                "user_id",
                "user",
                ForeignKeyAction::Cascade,
            ))
            .foreign_key(&mut fk(
                "group_user",
                "group_id",
                "group",
                ForeignKeyAction::Cascade,
            ))
            .to_owned(),
    )
    .await?;
    index(m, "group_user", &["user_id"], false).await?;
    index(m, "group_user", &["group_id"], false).await?;

    // Session tokens: `nonce` is the keyed hash of the bearer token.
    m.create_table(
        keyed("token", ColumnDef::new("nonce").text())
            .col(ColumnDef::new("user_id").uuid().not_null())
            .col(timestamptz("expires_at").not_null())
            .col(ColumnDef::new("user_agent").text())
            .col(ColumnDef::new("ip_address").text())
            .col(timestamptz("last_activity"))
            .col(created_at("created_at"))
            .foreign_key(&mut fk(
                "token",
                "user_id",
                "user",
                ForeignKeyAction::Cascade,
            ))
            .to_owned(),
    )
    .await?;
    index(m, "token", &["user_id"], false).await?;
    index(m, "token", &["expires_at"], false).await?;

    m.create_table(
        table("app_password")
            .col(ColumnDef::new("user_id").uuid().not_null())
            .col(ColumnDef::new("name").text().not_null())
            .col(ColumnDef::new("token_hash").text().not_null())
            .col(created_at("created_at"))
            .col(timestamptz("last_used_at"))
            .foreign_key(&mut fk(
                "app_password",
                "user_id",
                "user",
                ForeignKeyAction::Cascade,
            ))
            .to_owned(),
    )
    .await?;
    index(m, "app_password", &["token_hash"], true).await?;
    index(m, "app_password", &["user_id"], false).await
}
