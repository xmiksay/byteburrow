//! `entry` row primitives used inside the write path's transactions
//! (`write.rs`, `reconcile.rs`). Every insert is `INSERT … ON CONFLICT`
//! against the unique `(storage_id, path)`, so concurrent writers of one path
//! converge on one row (ADR 0011 decision 3).

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement, Value};
use uuid::Uuid;

use super::{EntryStat, Storage};
use crate::entity::entry::{self, EntryType};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

/// Normalized storage-relative path: no leading/trailing slash.
pub(crate) fn norm(path: &str) -> &str {
    path.trim_matches('/')
}

/// The parent directory of a normalized path (`None` at top level).
pub(crate) fn parent_of(path: &str) -> Option<&str> {
    path.rfind('/').map(|i| &path[..i])
}

/// `LIKE` pattern matching every strict descendant of `path`, with the
/// wildcards in `path` itself escaped (use with `ESCAPE '\'`).
pub(crate) fn descendants_pattern(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 2);
    for c in path.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push_str("/%");
    out
}

/// Whether a row still describes the file on disk. The DB keeps microseconds
/// (and rounds), so mtimes within 1 µs count as equal.
pub(crate) fn same_stat(row: &entry::Model, stat: &EntryStat) -> bool {
    row.entry_type == stat.entry_type
        && same_version(
            (row.size, row.modified_at),
            (stat.size as i64, stat.modified_at),
        )
}

/// Whether two `(size, mtime)` pairs describe the same file version, the
/// mtimes within the DB's microsecond rounding.
pub(crate) fn same_version(a: (i64, DateTime<Utc>), b: (i64, DateTime<Utc>)) -> bool {
    a.0 == b.0 && (a.1 - b.1).num_microseconds().is_some_and(|d| d.abs() <= 1)
}

fn entry_type_str(t: EntryType) -> &'static str {
    match t {
        EntryType::File => "file",
        EntryType::Directory => "directory",
        EntryType::Symlink => "symlink",
    }
}

/// The row at `path`, locked for the rest of the transaction.
pub(crate) async fn row_for_update<C: ConnectionTrait>(
    db: &C,
    storage_id: Uuid,
    path: &str,
) -> Result<Option<entry::Model>, DbErr> {
    entry::Model::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT * FROM entry WHERE storage_id = $1 AND path = $2 FOR UPDATE",
        [storage_id.into(), path.into()],
    ))
    .one(db)
    .await
}

/// The row at `path` locked for the transaction, like [`row_for_update`].
/// When there is no row yet the path itself is locked (advisory) and the
/// lookup repeated, so two transactions creating one path serialize and the
/// second sees the first one's row — and so the content it replaces.
pub(crate) async fn lock_path_row<C: ConnectionTrait>(
    db: &C,
    storage_id: Uuid,
    path: &str,
) -> Result<Option<entry::Model>, DbErr> {
    if let Some(row) = row_for_update(db, storage_id, path).await? {
        return Ok(Some(row));
    }
    lock_path(db, storage_id, path).await?;
    row_for_update(db, storage_id, path).await
}

/// The transaction-scoped advisory lock of `path` — the one
/// [`lock_path_row`] takes for a path without a row, and the S3 cleanup
/// takes for the paths it deletes and their ancestors.
pub(crate) async fn lock_path<C: ConnectionTrait>(
    db: &C,
    storage_id: Uuid,
    path: &str,
) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 1))",
        [format!("{storage_id}:{path}").into()],
    ))
    .await
    .map(drop)
}

/// The row at `path` (no lock).
pub(crate) async fn find_row<C: ConnectionTrait>(
    db: &C,
    storage_id: Uuid,
    path: &str,
) -> Result<Option<entry::Model>, DbErr> {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
}

/// A row [`Storage::delete_subtree`] deleted.
#[derive(Debug, FromQueryResult)]
pub(crate) struct Deleted {
    pub id: Uuid,
    pub path: String,
    /// `file`, `directory` or `symlink`.
    pub kind: String,
    pub hash: Option<Vec<u8>>,
    pub size: i64,
}

impl Deleted {
    pub(crate) fn is_dir(&self) -> bool {
        self.kind == "directory"
    }
}

/// A row to upsert at one path.
pub(crate) struct NewRow<'a> {
    pub path: &'a str,
    pub parent_id: Option<Uuid>,
    pub entry_type: EntryType,
    pub size: i64,
    pub modified_at: DateTime<Utc>,
    pub hash: Option<Vec<u8>>,
    /// The detected content type ([`super::detect`]); `None` with an
    /// unknown hash keeps the existing row's, like the hash.
    pub content_type: Option<&'a str>,
}

impl Storage {
    /// Insert or update the row at `row.path`; per-entry data (id, shares,
    /// owner, notify flag) of an existing row is kept. An unknown hash
    /// (`None`) keeps the existing row's hash while its kind, size and mtime
    /// still match: re-indexing a file ByteBurrow just wrote (the inotify
    /// echo of a put or copy) must not throw its hash away.
    pub(crate) async fn upsert_row<C: ConnectionTrait>(
        &self,
        db: &C,
        row: NewRow<'_>,
    ) -> Result<entry::Model, DbErr> {
        let hash: Value = row.hash.into();
        entry::Model::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO entry (id, storage_id, user_id, group_id, parent_id, path, hash, \
                 entry_type, notify, size, modified_at, created_at, content_type) \
             VALUES ($11, $1, $2, $3, $4, $5, $6, $7::entry_type_enum, false, $8, $9, $10, $12) \
             ON CONFLICT (storage_id, path) DO UPDATE SET parent_id = EXCLUDED.parent_id, \
                 hash = CASE WHEN EXCLUDED.hash IS NULL \
                         AND entry.entry_type = EXCLUDED.entry_type \
                         AND entry.size = EXCLUDED.size \
                         AND entry.modified_at = EXCLUDED.modified_at \
                     THEN entry.hash ELSE EXCLUDED.hash END, \
                 content_type = CASE WHEN EXCLUDED.hash IS NULL \
                         AND entry.entry_type = EXCLUDED.entry_type \
                         AND entry.size = EXCLUDED.size \
                         AND entry.modified_at = EXCLUDED.modified_at \
                     THEN COALESCE(EXCLUDED.content_type, entry.content_type) \
                     ELSE EXCLUDED.content_type END, \
                 entry_type = EXCLUDED.entry_type, \
                 size = EXCLUDED.size, modified_at = EXCLUDED.modified_at \
             RETURNING *",
            [
                self.model.id.into(),
                self.model.default_user.into(),
                self.model.default_group.into(),
                row.parent_id.into(),
                row.path.into(),
                hash,
                entry_type_str(row.entry_type).into(),
                row.size.into(),
                row.modified_at.into(),
                Utc::now().into(),
                crate::entity::new_id().into(),
                row.content_type.into(),
            ],
        ))
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotInserted)
    }

    /// Make sure every ancestor directory of `path` has a row; returns the
    /// id of `path`'s parent (`None` for a top-level path). Existing rows are
    /// not written, only `FOR KEY SHARE`-locked (a concurrent delete or
    /// rename of an ancestor waits for this transaction; other writers in the
    /// same directory do not). Every write path takes these locks top-down
    /// *before* locking its target rows, and subtree deletes lock
    /// parent-first ([`Self::delete_rows`]), so row locks are taken in one
    /// consistent order.
    pub(crate) async fn ensure_ancestors<C: ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
    ) -> Result<Option<Uuid>, DbErr> {
        Ok(self.ensure_ancestors_created(db, path).await?.0)
    }

    /// [`Self::ensure_ancestors`], also returning the ancestors whose rows
    /// it created (an S3 storage writes their marker objects).
    pub(crate) async fn ensure_ancestors_created<C: ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
    ) -> Result<(Option<Uuid>, Vec<String>), DbErr> {
        let mut parent_id = None;
        let mut created = Vec::new();
        let Some(parent) = parent_of(path) else {
            return Ok((None, created));
        };
        let mut end = 0;
        for segment in parent.split('/') {
            end += segment.len();
            let dir = &parent[..end];
            end += 1;
            // An S3 storage's stat reads the rows through the pool: not from
            // inside this transaction (a second connection per writer).
            let modified_at = match self.is_s3() {
                true => Utc::now(),
                false => self
                    .stat_entry(dir)
                    .await
                    .map(|s| s.modified_at)
                    .unwrap_or_else(|_| Utc::now()),
            };
            // A concurrent delete of the ancestor can commit between the
            // insert (a no-op: the row still existed) and the lock (which
            // then finds nothing): insert again.
            let mut row = None;
            for _ in 0..3 {
                if self.insert_dir_row(db, dir, parent_id, modified_at).await? {
                    created.push(dir.to_string());
                }
                row = entry::Model::find_by_statement(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "SELECT * FROM entry WHERE storage_id = $1 AND path = $2 FOR KEY SHARE",
                    [self.model.id.into(), dir.into()],
                ))
                .one(db)
                .await?;
                if row.is_some() {
                    break;
                }
            }
            let row =
                row.ok_or_else(|| DbErr::RecordNotFound(format!("ancestor {dir} vanished")))?;
            parent_id = Some(row.id);
        }
        Ok((parent_id, created))
    }

    /// Insert a directory row at `dir` unless one exists; whether it did.
    async fn insert_dir_row<C: ConnectionTrait>(
        &self,
        db: &C,
        dir: &str,
        parent_id: Option<Uuid>,
        modified_at: DateTime<Utc>,
    ) -> Result<bool, DbErr> {
        let done = db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO entry (id, storage_id, user_id, group_id, parent_id, path, \
                 entry_type, notify, size, modified_at, created_at) \
             VALUES ($8, $1, $2, $3, $4, $5, 'directory', false, 0, $6, $7) \
             ON CONFLICT (storage_id, path) DO NOTHING",
                [
                    self.model.id.into(),
                    self.model.default_user.into(),
                    self.model.default_group.into(),
                    parent_id.into(),
                    dir.into(),
                    modified_at.into(),
                    Utc::now().into(),
                    crate::entity::new_id().into(),
                ],
            ))
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Delete the row at `path` and every descendant, with their pending
    /// re-hash tasks; returns the content hashes they referenced (for
    /// [`super::gc::gc_hashes`]). Shares on them cascade.
    pub(crate) async fn delete_rows<C: ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
    ) -> Result<Vec<Vec<u8>>, DbErr> {
        let rows = self.delete_subtree(db, path).await?;
        Ok(rows.into_iter().filter_map(|r| r.hash).collect())
    }

    /// [`Self::delete_rows`] returning the deleted rows' paths and kinds
    /// too, parents first (`RETURNING` alone comes in heap order).
    pub(crate) async fn delete_subtree<C: ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
    ) -> Result<Vec<Deleted>, DbErr> {
        // Lock the subtree parent-first (a path sorts before its
        // descendants) — the order writers inside it take their
        // `ensure_ancestors` locks in. A bare DELETE locks in scan order and
        // can deadlock with a concurrent put under the subtree.
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT id FROM entry WHERE storage_id = $1 \
                 AND (path = $2 OR path LIKE $3 ESCAPE '\\') \
             ORDER BY path COLLATE \"C\" FOR UPDATE",
            [
                self.model.id.into(),
                path.into(),
                descendants_pattern(path).into(),
            ],
        ))
        .await?;
        let rows = Deleted::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "WITH d AS (DELETE FROM entry WHERE storage_id = $1 \
                 AND (path = $2 OR path LIKE $3 ESCAPE '\\') \
             RETURNING id, path, entry_type::text AS kind, hash, size) \
             SELECT * FROM d ORDER BY path COLLATE \"C\"",
            [
                self.model.id.into(),
                path.into(),
                descendants_pattern(path).into(),
            ],
        ))
        .all(db)
        .await?;
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        crate::job::queue::delete_rehash_tasks(db, &ids).await?;
        Ok(rows)
    }

    /// Move the row `id` to `to` (under `parent_id`) and rewrite the paths of
    /// its descendants in one statement. Ids — and so shares, owners and
    /// flags — are kept.
    pub(crate) async fn move_rows<C: ConnectionTrait>(
        &self,
        db: &C,
        id: Uuid,
        from: &str,
        to: &str,
        parent_id: Option<Uuid>,
    ) -> Result<(), DbErr> {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE entry SET path = $2 || substr(path, $3) \
             WHERE storage_id = $1 AND path LIKE $4 ESCAPE '\\'",
            [
                self.model.id.into(),
                to.into(),
                (from.chars().count() as i32 + 1).into(),
                descendants_pattern(from).into(),
            ],
        ))
        .await?;
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE entry SET path = $2, parent_id = $3 WHERE id = $1",
            [id.into(), to.into(), parent_id.into()],
        ))
        .await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "rows_tests.rs"]
mod tests;
