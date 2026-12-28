//! Per-content data keyed by hash (meta, photo, faces), contacts and the task
//! queue. Hash-keyed rows have no FK: content has no table of its own, its
//! rows are garbage-collected with the last entry that references it
//! (ADR 0011).

use super::{created_at, empty_array, fk, index, keyed, table, timestamptz};
use sea_orm_migration::prelude::*;

pub(super) async fn up(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    // `tags` holds tag ids (no FK, like `shared.user_ids`).
    m.create_table(
        keyed("meta", "hash", ColumnType::VarBinary(StringLen::None))
            .col(empty_array("tags", ColumnType::Uuid, "uuid"))
            .col(empty_array("keywords", ColumnType::Text, "text"))
            .col(
                ColumnDef::new("custom")
                    .json_binary()
                    .not_null()
                    .default(Expr::cust("'{}'::jsonb")),
            )
            .to_owned(),
    )
    .await?;

    m.create_table(
        keyed("photo", "hash", ColumnType::VarBinary(StringLen::None))
            .col(ColumnDef::new("latitude").double())
            .col(ColumnDef::new("longitude").double())
            .col(timestamptz("date"))
            .col(empty_array("keywords", ColumnType::Text, "text"))
            .col(ColumnDef::new("place").text())
            .to_owned(),
    )
    .await?;

    m.create_table(
        table("contact")
            .col(ColumnDef::new("name").text().not_null())
            .col(created_at("created_at"))
            .to_owned(),
    )
    .await?;

    // Deleting a contact deletes its faces (the exemplar pool shrinks).
    m.create_table(
        table("face_reference")
            .col(ColumnDef::new("contact_id").uuid())
            .col(ColumnDef::new("hash").binary().not_null())
            .col(ColumnDef::new("face_index").small_integer().not_null())
            .col(ColumnDef::new("bbox_x").integer().not_null())
            .col(ColumnDef::new("bbox_y").integer().not_null())
            .col(ColumnDef::new("bbox_w").integer().not_null())
            .col(ColumnDef::new("bbox_h").integer().not_null())
            .col(ColumnDef::new("embedding").binary().not_null())
            .col(ColumnDef::new("model_id").text().not_null())
            .col(ColumnDef::new("model_version").text().not_null())
            .col(ColumnDef::new("dim").integer().not_null())
            .col(
                ColumnDef::new("confirmed")
                    .boolean()
                    .not_null()
                    .default(false),
            )
            .col(ColumnDef::new("pinned").boolean().not_null().default(false))
            .foreign_key(&mut fk(
                "face_reference",
                "contact_id",
                "contact",
                ForeignKeyAction::Cascade,
            ))
            .to_owned(),
    )
    .await?;
    index(m, "face_reference", &["hash", "face_index"], true).await?;
    index(m, "face_reference", &["contact_id"], false).await?;

    // The durable work queue (ADR 0010): `(hash, kind, params_key)` is the
    // dedup key and the completion record.
    m.create_table(
        table("task")
            .col(ColumnDef::new("hash").binary().not_null())
            .col(ColumnDef::new("kind").text().not_null())
            .col(
                ColumnDef::new("params")
                    .json_binary()
                    .not_null()
                    .default(Expr::cust("'{}'::jsonb")),
            )
            .col(ColumnDef::new("params_key").text().not_null().default(""))
            .col(
                ColumnDef::new("status")
                    .text()
                    .not_null()
                    .default("pending"),
            )
            .col(timestamptz("lease_until"))
            .col(ColumnDef::new("attempts").integer().not_null().default(0))
            .col(created_at("next_attempt_at"))
            .col(ColumnDef::new("last_error").text())
            .col(created_at("created_at"))
            .check((
                Alias::new("ck_task_status"),
                Expr::col("status").is_in(["pending", "leased", "done", "failed"]),
            ))
            .to_owned(),
    )
    .await?;
    index(m, "task", &["hash", "kind", "params_key"], true).await?;
    index(m, "task", &["status", "next_attempt_at"], false).await
}
