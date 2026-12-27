//! `entry` row primitives used inside the write path's transactions
//! (`write.rs`, `reconcile.rs`). Every insert is `INSERT … ON CONFLICT`
//! against the unique `(storage_id, path)`, so concurrent writers of one path
//! converge on one row (ADR 0011 decision 3).

use chrono::{NaiveDateTime, Utc};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement, Value};

use super::{EntryStat, Storage};
use crate::entity::entry::{self, EntryType};
use crate::entity::{face_reference, meta, photo};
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
        && row.size == stat.size as i64
        && (row.modified_at - stat.modified_at.naive_utc())
            .num_microseconds()
            .is_some_and(|d| d.abs() <= 1)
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
    storage_id: i32,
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

/// The row at `path` (no lock).
pub(crate) async fn find_row<C: ConnectionTrait>(
    db: &C,
    storage_id: i32,
    path: &str,
) -> Result<Option<entry::Model>, DbErr> {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
}

/// A row to upsert at one path.
pub(crate) struct NewRow<'a> {
    pub path: &'a str,
    pub parent_id: Option<i32>,
    pub entry_type: EntryType,
    pub size: i64,
    pub modified_at: NaiveDateTime,
    pub hash: Option<Vec<u8>>,
}

impl Storage {
    /// Insert or update the row at `row.path`; per-entry data (id, shares,
    /// owner, notify flag) of an existing row is kept.
    pub(crate) async fn upsert_row<C: ConnectionTrait>(
        &self,
        db: &C,
        row: NewRow<'_>,
    ) -> Result<entry::Model, DbErr> {
        let hash: Value = row.hash.into();
        entry::Model::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO entry (storage_id, user_id, group_id, parent_id, path, hash, \
                 entry_type, notify, size, modified_at, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7::entry_type_enum, false, $8, $9, $10) \
             ON CONFLICT (storage_id, path) DO UPDATE SET parent_id = EXCLUDED.parent_id, \
                 hash = EXCLUDED.hash, entry_type = EXCLUDED.entry_type, \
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
                Utc::now().naive_utc().into(),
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
    /// *before* locking its target row, so lock order is consistent and
    /// concurrent writers cannot deadlock.
    pub(crate) async fn ensure_ancestors<C: ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
    ) -> Result<Option<i32>, DbErr> {
        let mut parent_id = None;
        let Some(parent) = parent_of(path) else {
            return Ok(None);
        };
        let mut end = 0;
        for segment in parent.split('/') {
            end += segment.len();
            let dir = &parent[..end];
            end += 1;
            let modified_at = self
                .stat_entry(dir)
                .await
                .map(|s| s.modified_at.naive_utc())
                .unwrap_or_else(|_| Utc::now().naive_utc());
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO entry (storage_id, user_id, group_id, parent_id, path, \
                     entry_type, notify, size, modified_at, created_at) \
                 VALUES ($1, $2, $3, $4, $5, 'directory', false, 0, $6, $7) \
                 ON CONFLICT (storage_id, path) DO NOTHING",
                [
                    self.model.id.into(),
                    self.model.default_user.into(),
                    self.model.default_group.into(),
                    parent_id.into(),
                    dir.into(),
                    modified_at.into(),
                    Utc::now().naive_utc().into(),
                ],
            ))
            .await?;
            let row = entry::Model::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT * FROM entry WHERE storage_id = $1 AND path = $2 FOR KEY SHARE",
                [self.model.id.into(), dir.into()],
            ))
            .one(db)
            .await?
            .ok_or_else(|| DbErr::RecordNotFound(format!("ancestor {dir} vanished")))?;
            parent_id = Some(row.id);
        }
        Ok(parent_id)
    }

    /// Delete the row at `path` and every descendant; returns the content
    /// hashes they referenced (for [`gc_hashes`]). Shares on them cascade.
    pub(crate) async fn delete_rows<C: ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
    ) -> Result<Vec<Vec<u8>>, DbErr> {
        #[derive(FromQueryResult)]
        struct Deleted {
            hash: Option<Vec<u8>>,
        }
        let rows = Deleted::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM entry WHERE storage_id = $1 \
                 AND (path = $2 OR path LIKE $3 ESCAPE '\\') \
             RETURNING hash",
            [
                self.model.id.into(),
                path.into(),
                descendants_pattern(path).into(),
            ],
        ))
        .all(db)
        .await?;
        Ok(rows.into_iter().filter_map(|r| r.hash).collect())
    }

    /// Move the row `id` to `to` (under `parent_id`) and rewrite the paths of
    /// its descendants in one statement. Ids — and so shares, owners and
    /// flags — are kept.
    pub(crate) async fn move_rows<C: ConnectionTrait>(
        &self,
        db: &C,
        id: i32,
        from: &str,
        to: &str,
        parent_id: Option<i32>,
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

/// Of `hashes`, delete the per-content data (meta, photo, face_reference,
/// tasks) of those no entry references any more, in the caller's
/// transaction (ADR 0011 decision 6). Returns the orphaned hashes so their
/// thumbnails can be removed after commit ([`remove_thumbnails`]).
pub(crate) async fn gc_hashes<C: ConnectionTrait>(
    db: &C,
    hashes: Vec<Vec<u8>>,
) -> Result<Vec<Vec<u8>>, DbErr> {
    let mut hashes = hashes;
    hashes.sort();
    hashes.dedup();
    let mut orphans = Vec::new();
    for hash in hashes {
        crate::job::queue::lock_hash(db, &hash).await?;
        let referenced = entry::Entity::find()
            .filter(entry::Column::Hash.eq(hash.clone()))
            .one(db)
            .await?
            .is_some();
        if !referenced {
            orphans.push(hash);
        }
    }
    if orphans.is_empty() {
        return Ok(orphans);
    }
    meta::Entity::delete_many()
        .filter(meta::Column::Hash.is_in(orphans.clone()))
        .exec(db)
        .await?;
    photo::Entity::delete_many()
        .filter(photo::Column::Hash.is_in(orphans.clone()))
        .exec(db)
        .await?;
    face_reference::Entity::delete_many()
        .filter(face_reference::Column::Hash.is_in(orphans.clone()))
        .exec(db)
        .await?;
    crate::job::queue::delete_for_hashes(db, &orphans).await?;
    Ok(orphans)
}

/// Best-effort removal of the thumbnails of garbage-collected content; call
/// after the transaction that dropped the last reference committed.
pub(crate) async fn remove_thumbnails(hashes: &[Vec<u8>]) {
    if hashes.is_empty() {
        return;
    }
    let dir = std::path::PathBuf::from(&crate::config::Config::get().thumbnail_storage);
    for hash in hashes {
        let hex = hex::encode(hash);
        for size in super::thumbnail::SIZES {
            let path = super::thumbnail::get_thumbnail_path(&dir, &hex, size);
            match tokio::fs::remove_file(&path).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(hash = %hex, size, error = %e, "Failed to remove thumbnail")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descendants_pattern_escapes_like_wildcards() {
        assert_eq!(descendants_pattern("a/b"), "a/b/%");
        assert_eq!(descendants_pattern("100%_done"), "100\\%\\_done/%");
        assert_eq!(descendants_pattern("back\\slash"), "back\\\\slash/%");
    }

    #[test]
    fn parent_and_norm() {
        assert_eq!(norm("/a/b/"), "a/b");
        assert_eq!(parent_of("a/b/c"), Some("a/b"));
        assert_eq!(parent_of("a"), None);
    }

    #[test]
    fn same_stat_tolerates_db_microsecond_rounding_only() {
        let now = Utc::now();
        let row = entry::Model {
            id: 1,
            storage_id: 1,
            user_id: 1,
            group_id: 1,
            parent_id: None,
            path: "f".into(),
            hash: None,
            entry_type: EntryType::File,
            notify: false,
            size: 10,
            modified_at: now.naive_utc(),
            created_at: now.naive_utc(),
        };
        let stat = EntryStat {
            entry_type: EntryType::File,
            size: 10,
            modified_at: now + chrono::Duration::nanoseconds(400),
            created_at: None,
        };
        assert!(same_stat(&row, &stat));
        assert!(!same_stat(&row, &EntryStat { size: 11, ..stat }));
        assert!(!same_stat(
            &row,
            &EntryStat {
                modified_at: now + chrono::Duration::milliseconds(3),
                ..stat
            }
        ));
    }
}
