//! Tags, storages, entries, shares and WebDAV locks.

use super::{created_at, empty_array, fk, index, table, timestamptz};
use sea_orm_migration::prelude::extension::postgres::Type;
use sea_orm_migration::prelude::*;

const ENTRY_TYPE: &str = "entry_type_enum";
const ENTRY_TYPES: [&str; 3] = ["file", "directory", "symlink"];

pub(super) async fn up(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.create_table(
        table("tag")
            .col(ColumnDef::new("name").text().not_null())
            .col(ColumnDef::new("description").text())
            .to_owned(),
    )
    .await?;

    // Deleting a user or group that still owns a storage default is refused.
    m.create_table(
        table("storage")
            .col(ColumnDef::new("name").text().not_null())
            .col(ColumnDef::new("description").text())
            .col(ColumnDef::new("path").text().not_null())
            .col(ColumnDef::new("default_user").uuid().not_null())
            .col(ColumnDef::new("default_group").uuid().not_null())
            .col(
                ColumnDef::new("ignore_patterns")
                    .text()
                    .not_null()
                    .default(".git,.cache,node_modules,.DS_Store,__pycache__,.Trash"),
            )
            .foreign_key(&mut fk(
                "storage",
                "default_user",
                "user",
                ForeignKeyAction::Restrict,
            ))
            .foreign_key(&mut fk(
                "storage",
                "default_group",
                "group",
                ForeignKeyAction::Restrict,
            ))
            .to_owned(),
    )
    .await?;
    index(m, "storage", &["default_user"], false).await?;
    index(m, "storage", &["default_group"], false).await?;

    m.create_type(
        Type::create()
            .as_enum(ENTRY_TYPE)
            .values(ENTRY_TYPES)
            .to_owned(),
    )
    .await?;
    // One row per path (ADR 0011): `(storage_id, path)` is the identity every
    // write upserts on. Owner/group deletion is refused while they own entries.
    m.create_table(
        table("entry")
            .col(ColumnDef::new("storage_id").uuid().not_null())
            .col(ColumnDef::new("user_id").uuid().not_null())
            .col(ColumnDef::new("group_id").uuid().not_null())
            .col(ColumnDef::new("parent_id").uuid())
            .col(ColumnDef::new("path").text().not_null())
            .col(ColumnDef::new("hash").binary())
            .col(
                ColumnDef::new("entry_type")
                    .enumeration(ENTRY_TYPE, ENTRY_TYPES)
                    .not_null(),
            )
            .col(ColumnDef::new("notify").boolean().not_null().default(false))
            .col(ColumnDef::new("size").big_integer().not_null())
            .col(timestamptz("modified_at").not_null())
            .col(created_at("created_at"))
            .foreign_key(&mut fk(
                "entry",
                "storage_id",
                "storage",
                ForeignKeyAction::Cascade,
            ))
            .foreign_key(&mut fk(
                "entry",
                "user_id",
                "user",
                ForeignKeyAction::Restrict,
            ))
            .foreign_key(&mut fk(
                "entry",
                "group_id",
                "group",
                ForeignKeyAction::Restrict,
            ))
            .foreign_key(&mut fk(
                "entry",
                "parent_id",
                "entry",
                ForeignKeyAction::Cascade,
            ))
            .to_owned(),
    )
    .await?;
    index(m, "entry", &["storage_id", "path"], true).await?;
    index(m, "entry", &["user_id"], false).await?;
    index(m, "entry", &["group_id"], false).await?;
    index(m, "entry", &["parent_id"], false).await?;
    index(m, "entry", &["hash"], false).await?;

    // `user_ids`/`group_ids` are id arrays (no FK): a deleted recipient is
    // simply never matched again.
    m.create_table(
        table("shared")
            .col(ColumnDef::new("path_id").uuid().not_null())
            .col(ColumnDef::new("owner_id").uuid().not_null())
            .col(ColumnDef::new("token").text())
            .col(
                ColumnDef::new("can_write")
                    .boolean()
                    .not_null()
                    .default(false),
            )
            .col(empty_array("user_ids", ColumnType::Uuid, "uuid"))
            .col(empty_array("group_ids", ColumnType::Uuid, "uuid"))
            .col(timestamptz("expires_at"))
            .col(created_at("created_at"))
            .foreign_key(&mut fk(
                "shared",
                "path_id",
                "entry",
                ForeignKeyAction::Cascade,
            ))
            .foreign_key(&mut fk(
                "shared",
                "owner_id",
                "user",
                ForeignKeyAction::Restrict,
            ))
            .to_owned(),
    )
    .await?;
    index(m, "shared", &["token"], true).await?;
    index(m, "shared", &["path_id"], false).await?;
    index(m, "shared", &["owner_id"], false).await?;

    m.create_table(
        table("dav_lock")
            .col(ColumnDef::new("token").text().not_null())
            .col(ColumnDef::new("storage_id").uuid().not_null())
            .col(ColumnDef::new("path").text().not_null())
            .col(ColumnDef::new("depth").small_integer().not_null())
            .col(ColumnDef::new("owner").text().not_null())
            .col(ColumnDef::new("user_id").uuid().not_null())
            .col(timestamptz("expires_at").not_null())
            .foreign_key(&mut fk(
                "dav_lock",
                "storage_id",
                "storage",
                ForeignKeyAction::Cascade,
            ))
            .foreign_key(&mut fk(
                "dav_lock",
                "user_id",
                "user",
                ForeignKeyAction::Cascade,
            ))
            .to_owned(),
    )
    .await?;
    index(m, "dav_lock", &["token"], true).await?;
    index(m, "dav_lock", &["storage_id", "path"], false).await?;
    index(m, "dav_lock", &["user_id"], false).await
}

pub(super) async fn drop_types(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.drop_type(Type::drop().name(ENTRY_TYPE).if_exists().to_owned())
        .await
}
