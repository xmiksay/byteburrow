//! Reconciling changes made **outside** ByteBurrow (inotify, scan) into the
//! `entry` rows — the same row primitives and transactions as the write path
//! (`write.rs`), but the filesystem change already happened. A changed file
//! is detected by size + mtime and re-hashed by a queued `hash` task; an
//! unchanged one costs a `stat` only (ADR 0011 decisions 4 and 5).

use std::collections::HashSet;
use std::io;
use uuid::Uuid;

use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use super::EntryStat;
use super::Storage;
use super::gc::{gc_hashes, remove_thumbnails};
use super::rows::{NewRow, find_row, lock_path_row, norm, same_stat};
use super::temp::{is_temp_name, sweep_if_stale};
use super::write::WriteError;
use crate::entity::entry::{self, EntryType};
use crate::job::queue;

/// Whether a row already describes the path on disk: any non-file whose
/// kind matches, or a hashed and typed file with the same size and mtime.
/// A hashed file without a type (indexed before `entry.content_type`
/// existed) counts as changed, so a scan re-hashes it and stores its type.
fn unchanged(row: &entry::Model, stat: &EntryStat) -> bool {
    row.entry_type == stat.entry_type
        && (stat.entry_type != EntryType::File
            || (row.hash.is_some() && row.content_type.is_some() && same_stat(row, stat)))
}

/// What [`Storage::reconcile_path`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconciled {
    /// The row matches the disk (for a file: hashed, same size and mtime).
    Unchanged,
    /// A new row was inserted (a file's hashing is queued).
    Created,
    /// The file changed (or was never hashed or typed); its re-hash is
    /// queued.
    Changed,
    /// Nothing on disk; any rows were dropped.
    Missing,
}

/// Summary of [`Storage::scan`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ScanSummary {
    /// Rows the scan inserted.
    pub created: usize,
    /// Files whose hashing was queued.
    pub queued: usize,
}

impl Storage {
    /// Bring the row of one path in line with the disk.
    pub async fn reconcile_path(
        &self,
        db: &DatabaseConnection,
        path: &str,
    ) -> Result<(Reconciled, Option<entry::Model>), WriteError> {
        let rel = norm(path);
        let stat = match self.stat_entry(rel).await {
            Ok(stat) => stat,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.forget(db, rel).await?;
                return Ok((Reconciled::Missing, None));
            }
            Err(e) => return Err(e.into()),
        };

        // Fast path without locks or writes: an unchanged path (the common
        // case of a re-scan) costs one SELECT and a `stat`.
        if let Some(row) = find_row(db, self.model.id, rel).await?
            && unchanged(&row, &stat)
        {
            return Ok((Reconciled::Unchanged, Some(row)));
        }

        let txn = self.begin_write(db).await?;
        let parent_id = self.ensure_ancestors(&txn, rel).await?;
        let existing = lock_path_row(&txn, self.model.id, rel).await?;
        let mut stale = Vec::new();
        let (outcome, row) = match existing {
            Some(row) if row.entry_type == stat.entry_type => {
                if unchanged(&row, &stat) {
                    (Reconciled::Unchanged, row)
                } else {
                    queue::enqueue_rehash(
                        &txn,
                        row.id,
                        stat.size,
                        stat.modified_at,
                        queue::OnExisting::RearmIfChanged,
                    )
                    .await?;
                    (Reconciled::Changed, row)
                }
            }
            other => {
                if other.is_some() {
                    // Replaced by a different kind of entry.
                    stale = self.delete_rows(&txn, rel).await?;
                }
                let row = self.insert_untracked(&txn, rel, parent_id).await?;
                (Reconciled::Created, row)
            }
        };
        let orphans = gc_hashes(&txn, stale).await?;
        txn.commit().await?;
        remove_thumbnails(db, &orphans).await;
        if outcome != Reconciled::Unchanged {
            queue::wake();
        }
        Ok((outcome, Some(row)))
    }

    /// The row at `path`, inserted from the disk when missing.
    pub async fn ensure_entry(
        &self,
        db: &DatabaseConnection,
        path: &str,
    ) -> Result<entry::Model, WriteError> {
        match self.reconcile_path(db, path).await? {
            (_, Some(row)) => Ok(row),
            (_, None) => Err(WriteError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("Path {path} not found on disk"),
            ))),
        }
    }

    /// Drop the rows of `path` and its subtree (gone from disk), re-checked
    /// under the path's row lock the write path holds until it commits — a
    /// path a concurrent put just created is kept. On S3 rows are the tree.
    pub async fn forget(&self, db: &DatabaseConnection, path: &str) -> Result<(), WriteError> {
        let rel = norm(path);
        let txn = self.begin_write(db).await?;
        let row = lock_path_row(&txn, self.model.id, rel).await?;
        let exists = match self.is_s3() {
            true => Ok(rel.is_empty() || row.is_some()),
            false => self.stat_entry(rel).await.map(|_| true),
        };
        match exists {
            Ok(true) => return Ok(()),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let hashes = self.delete_rows(&txn, rel).await?;
        let orphans = gc_hashes(&txn, hashes).await?;
        txn.commit().await?;
        remove_thumbnails(db, &orphans).await;
        Ok(())
    }

    /// An external rename `from` → `to` (paired inotify events). When the
    /// rows still sit at `from`, they move with their ids — shares and flags
    /// survive, a directory's subtree included. Otherwise (ByteBurrow made
    /// the rename itself, or `from` was never tracked) `to` is reconciled.
    pub async fn reconcile_rename(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
    ) -> Result<(), WriteError> {
        let (from, to) = (norm(from), norm(to));
        let dst = match self.stat_entry(to).await {
            Ok(stat) => stat,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Moved on again already; the later events settle `to`.
                return self.reconcile_remove(db, from).await;
            }
            Err(e) => return Err(e.into()),
        };
        let source_gone = matches!(
            self.stat_entry(from).await,
            Err(e) if e.kind() == io::ErrorKind::NotFound
        );

        let txn = self.begin_write(db).await?;
        let parent_id = self.ensure_ancestors(&txn, to).await?;
        let row = self.lock_pair(&txn, from, to).await?;
        match row {
            Some(row) if source_gone && row.entry_type == dst.entry_type => {
                let stale = self.delete_rows(&txn, to).await?;
                self.move_rows(&txn, row.id, from, to, parent_id).await?;
                if row.is_file() && !same_stat(&row, &dst) {
                    queue::enqueue_rehash(
                        &txn,
                        row.id,
                        dst.size,
                        dst.modified_at,
                        queue::OnExisting::RearmIfChanged,
                    )
                    .await?;
                } else {
                    // Unchanged bytes: the type follows the new name.
                    self.retype_moved(&txn, &row, &stale, to, to).await?;
                }
                let orphans = gc_hashes(&txn, stale).await?;
                txn.commit().await?;
                remove_thumbnails(db, &orphans).await;
                queue::wake();
                Ok(())
            }
            _ => {
                drop(txn);
                self.reconcile_remove(db, from).await?;
                self.scan(db, to).await.map(|_| ())
            }
        }
    }

    /// An external removal: drop the rows unless the path exists again.
    pub async fn reconcile_remove(
        &self,
        db: &DatabaseConnection,
        path: &str,
    ) -> Result<(), WriteError> {
        match self.stat_entry(norm(path)).await {
            Ok(_) => self.reconcile_path(db, path).await.map(|_| ()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.forget(db, path).await,
            Err(e) => Err(e.into()),
        }
    }

    /// Reconcile `path` and, for a directory, its whole subtree: new paths
    /// get rows, changed files a queued re-hash, vanished children lose
    /// their rows. Ignored and in-flight upload names are skipped;
    /// symlinked directories are not descended into. `""` scans the storage.
    pub async fn scan(
        &self,
        db: &DatabaseConnection,
        path: &str,
    ) -> Result<ScanSummary, WriteError> {
        self.refuse_s3(super::S3_NO_SCAN)?;
        let patterns = crate::ignore::parse_patterns(&self.model.ignore_patterns);
        let skip = |p: &str| crate::ignore::is_ignored(p, &patterns) || is_temp_name(p);
        let mut summary = ScanSummary::default();
        let root = norm(path).to_string();
        if !root.is_empty() && skip(&root) {
            return Ok(summary);
        }
        let mut stack = vec![(root, true)];
        while let Some((rel, descend)) = stack.pop() {
            if !rel.is_empty() {
                match self.reconcile_path(db, &rel).await {
                    Ok((outcome, row)) => {
                        let is_file = row.as_ref().is_some_and(|r| r.is_file());
                        match outcome {
                            Reconciled::Created => {
                                summary.created += 1;
                                summary.queued += usize::from(is_file);
                            }
                            Reconciled::Changed => summary.queued += 1,
                            Reconciled::Unchanged | Reconciled::Missing => {}
                        }
                        if !row.is_some_and(|r| r.is_directory()) {
                            continue;
                        }
                    }
                    Err(WriteError::Io(e)) => {
                        tracing::warn!(path = %rel, error = %e, "Scan: skipping unreadable entry");
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            if !descend {
                continue;
            }
            let children = match self.list_directory_fs(&rel).await {
                Ok(v) => v,
                Err(e) if e.kind() == io::ErrorKind::NotFound && !rel.is_empty() => continue,
                Err(e) => return Err(e.into()),
            };
            let on_disk: HashSet<&str> = children.iter().map(|c| c.path.as_str()).collect();
            self.forget_vanished(db, &rel, &on_disk).await?;
            for child in &children {
                if is_temp_name(&child.path) {
                    // Left behind by a crash mid-upload/copy once stale.
                    if let Ok(full) = self.resolve_safe_path_lexical(&child.path).await {
                        sweep_if_stale(&full).await;
                    }
                } else if !skip(&child.path) {
                    let descend = child.entry_type == EntryType::Directory;
                    stack.push((child.path.clone(), descend));
                }
            }
        }
        Ok(summary)
    }

    /// Drop the rows of `dir`'s children that are no longer on disk.
    async fn forget_vanished(
        &self,
        db: &DatabaseConnection,
        dir: &str,
        on_disk: &HashSet<&str>,
    ) -> Result<(), WriteError> {
        let mut query = entry::Entity::find().filter(entry::Column::StorageId.eq(self.model.id));
        query = if dir.is_empty() {
            query.filter(entry::Column::ParentId.is_null())
        } else {
            match find_row(db, self.model.id, dir).await? {
                Some(row) => query.filter(entry::Column::ParentId.eq(row.id)),
                None => return Ok(()),
            }
        };
        for row in query.all(db).await? {
            if !row.path.is_empty() && !on_disk.contains(row.path.as_str()) {
                self.forget(db, &row.path).await?;
            }
        }
        Ok(())
    }

    /// Insert the row of an on-disk path with an unknown hash; a file's
    /// hashing is queued.
    async fn insert_untracked<C: sea_orm::ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
        parent_id: Option<Uuid>,
    ) -> Result<entry::Model, WriteError> {
        let stat = self.stat_entry(path).await?;
        self.insert_with_stat(db, path, parent_id, &stat).await
    }

    /// [`Self::insert_untracked`] with the stat given. Hashing is queued
    /// only when the row has no hash for this stat — an existing row the
    /// file still matches keeps its hash ([`Self::upsert_row`]).
    async fn insert_with_stat<C: sea_orm::ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
        parent_id: Option<Uuid>,
        stat: &EntryStat,
    ) -> Result<entry::Model, WriteError> {
        let row = self
            .upsert_row(
                db,
                NewRow {
                    path,
                    parent_id,
                    entry_type: stat.entry_type,
                    size: stat.size as i64,
                    modified_at: stat.modified_at,
                    hash: None,
                    content_type: None,
                },
            )
            .await?;
        if row.is_file() && !unchanged(&row, stat) {
            queue::enqueue_rehash(
                db,
                row.id,
                stat.size,
                stat.modified_at,
                queue::OnExisting::RearmIfChanged,
            )
            .await?;
        }
        Ok(row)
    }

    /// Track an untracked path that the write path is moving into place
    /// (`stat` is the source's); a file's hashing is queued.
    pub(crate) async fn track<C: sea_orm::ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
        parent_id: Option<Uuid>,
        stat: &EntryStat,
    ) -> Result<(), WriteError> {
        self.insert_with_stat(db, path, parent_id, stat).await?;
        Ok(())
    }

    /// Set the notify (inotify watch) flag on a directory, tracking it first
    /// when it has no row yet.
    pub async fn set_notify(
        &self,
        db: &DatabaseConnection,
        sub_path: &str,
        notify: bool,
    ) -> Result<Uuid, WriteError> {
        self.refuse_s3(super::S3_NO_WATCH)?;
        let row = self.ensure_entry(db, sub_path).await?;
        entry::Entity::update_many()
            .col_expr(
                entry::Column::Notify,
                sea_orm::sea_query::Expr::value(notify),
            )
            .filter(entry::Column::Id.eq(row.id))
            .exec(db)
            .await?;
        Ok(row.id)
    }
}
