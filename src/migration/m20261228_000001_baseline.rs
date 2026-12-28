//! The baseline schema (#93): every table the core uses, created in one step
//! on an empty database. It replaced the 27 incremental migrations; there is
//! no upgrade path from them — a deployment starts from a fresh database.
//!
//! Conventions:
//! - Every table with a surrogate key has `id uuid`, a UUIDv7 generated in
//!   Rust (`crate::entity::new_id`) — no database default, so an insert that
//!   forgets it fails loudly. UUIDv7 is time-ordered, so `ORDER BY id` is
//!   creation-time order (millisecond precision, monotonic per process; ids
//!   are made before the INSERT, so concurrent writers may commit out of id
//!   order) — deterministic, which is all the listings need.
//!   Content-addressed tables keep their hash key.
//! - Timestamps are `timestamptz`; text columns are `text`.
//! - Names: `pk_<table>`, `fk_<table>_<col>`, `uq_<table>_<cols>`,
//!   `idx_<table>_<cols>`, `ck_<table>_<col>`. Every FK column leads an index.
//!
//! `down` drops everything `up` created except the `vector` extension: it may
//! be shared with other databases' objects and creating it needs privileges
//! the app role may lack on a re-`up`.

use sea_orm_migration::prelude::*;

mod accounts;
mod content;
mod files;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// Tables in creation order; `down` drops them in reverse.
const TABLES: &[&str] = &[
    "user",
    "group",
    "group_user",
    "token",
    "app_password",
    "tag",
    "storage",
    "entry",
    "shared",
    "dav_lock",
    "meta",
    "photo",
    "contact",
    "face_reference",
    "task",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Required by ADR 0019 (face search, #94); no table uses it yet.
        manager
            .get_connection()
            .execute_unprepared("CREATE EXTENSION IF NOT EXISTS vector")
            .await
            .map_err(|e| {
                DbErr::Migration(format!(
                    "could not create the pgvector extension (ADR 0019) — is it \
                     installed, and may this role create it? {e}"
                ))
            })?;
        accounts::up(manager).await?;
        files::up(manager).await?;
        content::up(manager).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in TABLES.iter().rev() {
            manager
                .drop_table(Table::drop().table(*table).if_exists().to_owned())
                .await?;
        }
        files::drop_types(manager).await
    }
}

/// A table keyed by a Rust-generated UUIDv7 `id` (see the module docs).
fn table(name: &'static str) -> TableCreateStatement {
    Table::create()
        .table(name)
        .col(ColumnDef::new("id").uuid().not_null())
        .primary_key(Index::create().name(format!("pk_{name}")).col("id"))
        .to_owned()
}

/// A table keyed by one non-surrogate column (a content hash, a token).
fn keyed(name: &'static str, key: &mut ColumnDef) -> TableCreateStatement {
    let col = key.get_column_name();
    Table::create()
        .table(name)
        .col(key.not_null())
        .primary_key(Index::create().name(format!("pk_{name}")).col(col))
        .to_owned()
}

/// A `uuid` column referencing `to.id`.
fn fk(
    table: &'static str,
    col: &'static str,
    to: &'static str,
    on_delete: ForeignKeyAction,
) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .name(format!("fk_{table}_{col}"))
        .from(table, col)
        .to(to, "id")
        .on_delete(on_delete)
        .to_owned()
}

fn timestamptz(col: &'static str) -> ColumnDef {
    ColumnDef::new(col).timestamp_with_time_zone().to_owned()
}

/// `created_at`-style column: `NOT NULL DEFAULT now()`.
fn created_at(col: &'static str) -> ColumnDef {
    timestamptz(col)
        .not_null()
        .default(Expr::current_timestamp())
        .to_owned()
}

/// An array column defaulting to the empty array.
fn empty_array(col: &'static str, elem: ColumnType, sql_type: &str) -> ColumnDef {
    ColumnDef::new(col)
        .array(elem)
        .not_null()
        .default(Expr::cust(format!("'{{}}'::{sql_type}[]")))
        .to_owned()
}

/// `idx_<table>_<cols>` (or `uq_…` when `unique`).
async fn index(
    manager: &SchemaManager<'_>,
    table: &'static str,
    cols: &[&'static str],
    unique: bool,
) -> Result<(), DbErr> {
    let prefix = if unique { "uq" } else { "idx" };
    let mut idx = Index::create();
    idx.name(format!("{prefix}_{table}_{}", cols.join("_")))
        .table(table);
    for col in cols {
        idx.col(*col);
    }
    if unique {
        idx.unique();
    }
    manager.create_index(idx).await
}
