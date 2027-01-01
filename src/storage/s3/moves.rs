//! `rename` and `copy` of an S3 storage (ADR 0021 decision 5): per-object
//! server-side copies, not atomic. Inside the transaction — rows written,
//! locks held — every file object of the source subtree is copied to its
//! new key (directories are rows only); the transaction commits; a move then deletes the old keys
//! ([`Storage::s3_cleanup`]). A failure before commit leaves the old state:
//! the copies are deleted while the locks are still held, and a retry
//! starts over. `overwrite` deletes the destination's rows in the same
//! transaction and sets its objects aside first (`aside.rs`), restored on
//! failure — the copies never land on live objects.

use sea_orm::{DatabaseConnection, DbBackend, Statement};
use std::collections::HashMap;
use std::io;
use uuid::Uuid;

use super::upload::copy;
use super::write::{check_segments, now};
use crate::entity::entry::{self, EntryType};
use crate::job::queue;
use crate::storage::expected::gone_is_changed;
use crate::storage::gc::{gc_hashes, remove_thumbnails};
use crate::storage::rename::check_pair;
use crate::storage::rows::{
    Deleted, NewRow, descendants_pattern, find_row, lock_path, lock_path_row, norm, parent_of,
};
use crate::storage::write::{WriteError, already_exists};
use crate::storage::{Expected, SNIFF_LEN, Storage, detect, same_extension};
use sea_orm::FromQueryResult;

/// Where `path` (`from` or below it) lands under `to`.
fn moved(path: &str, from: &str, to: &str) -> String {
    format!("{to}{}", &path[from.len()..])
}

impl Storage {
    pub(crate) async fn s3_rename(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
        overwrite: bool,
        expected: Option<&Expected>,
    ) -> Result<(), WriteError> {
        let (from, to) = (norm(from), norm(to));
        check_pair(from, to)?;
        check_segments(from)?;
        check_segments(to)?;
        if from == to {
            return Ok(());
        }
        self.s3_precheck_pair(db, from, to, overwrite)
            .await
            .map_err(|e| gone_is_changed(e, expected))?;
        let txn = self.begin_write(db).await?;
        let parent_id = self.ensure_ancestors(&txn, to).await?;
        self.s3_require_dirs(&txn, to).await?;
        let row = self.lock_pair(&txn, from, to).await?;
        if let Some(expected) = expected {
            self.check_expected(row.as_ref(), from, expected).await?;
        }
        let row = row.ok_or_else(|| WriteError::Io(io::ErrorKind::NotFound.into()))?;
        let dest = self.s3_take_destination(&txn, to, overwrite).await?;
        let stale: Vec<Vec<u8>> = dest.iter().filter_map(|d| d.hash.clone()).collect();
        let subtree = subtree(&txn, self.model.id, from, "").await?;
        self.move_rows(&txn, row.id, from, to, parent_id).await?;
        let queued = self.retype_moved(&txn, &row, &stale, to, from).await?;
        let orphans = gc_hashes(&txn, stale).await?;
        let targets: Vec<String> = files(&subtree).map(|r| moved(&r.path, from, to)).collect();
        let aside = self.s3_set_aside(&dest).await?;
        if let Err(e) = self.s3_copy_objects(&subtree, from, to).await {
            self.s3_undo(&targets, aside).await;
            return Err(e.into());
        }
        if let Err(e) = txn.commit().await {
            self.s3_keep_aside(aside);
            return Err(e.into());
        }
        if let Some(aside) = &aside {
            self.s3_drop_aside(aside).await;
        }
        remove_thumbnails(db, &orphans).await;
        let old = files(&subtree).map(|r| r.path.clone()).collect();
        self.s3_cleanup(db, old).await;
        if queued {
            queue::wake();
        }
        Ok(())
    }

    pub(crate) async fn s3_copy(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> Result<(), WriteError> {
        let (from, to) = (norm(from), norm(to));
        check_pair(from, to)?;
        check_segments(from)?;
        check_segments(to)?;
        if from == to {
            return Ok(());
        }
        self.s3_precheck_pair(db, from, to, overwrite).await?;
        let txn = self.begin_write(db).await?;
        let top_parent = self.ensure_ancestors(&txn, to).await?;
        self.s3_require_dirs(&txn, to).await?;
        lock_path_row(&txn, self.model.id, to).await?;
        let dest = self.s3_take_destination(&txn, to, overwrite).await?;
        // FOR SHARE: a put replacing a source file meanwhile commits first,
        // and its new row (hash, size) is what the object copy will carry.
        let source = subtree(&txn, self.model.id, from, " FOR SHARE").await?;
        if source.is_empty() {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        let stale: Vec<Vec<u8>> = dest.iter().filter_map(|d| d.hash.clone()).collect();
        let mut hashes: Vec<&[u8]> = source.iter().filter_map(|r| r.hash.as_deref()).collect();
        hashes.extend(stale.iter().map(Vec::as_slice));
        queue::lock_hashes(&txn, &hashes).await?;
        let mut ids: HashMap<String, Uuid> = HashMap::new();
        let mut targets = Vec::with_capacity(source.len());
        for src in &source {
            let dst = moved(&src.path, from, to);
            let content_type = match src.entry_type {
                EntryType::File => Some(match &src.content_type {
                    Some(t) if same_extension(&src.path, &dst) => t.clone(),
                    _ => {
                        let size = u64::try_from(src.size).unwrap_or(0);
                        let head = self.s3_head(&src.path, size, SNIFF_LEN).await?;
                        detect(&dst, &head, size).to_string()
                    }
                }),
                _ => None,
            };
            let content_type = content_type.as_deref();
            let parent_id = match dst == to {
                true => top_parent,
                false => parent_of(&dst).and_then(|p| ids.get(p).copied()),
            };
            let row = self
                .upsert_row(
                    &txn,
                    NewRow {
                        path: &dst,
                        parent_id,
                        entry_type: src.entry_type,
                        size: src.size,
                        modified_at: now(),
                        hash: src.hash.clone(),
                        content_type,
                    },
                )
                .await?;
            if let (Some(hash), Some(t)) = (&src.hash, content_type) {
                queue::enqueue_content(&txn, hash, t).await?;
            }
            if src.entry_type == EntryType::File {
                targets.push(dst.clone());
            }
            ids.insert(dst, row.id);
        }
        let orphans = gc_hashes(&txn, stale).await?;
        let aside = self.s3_set_aside(&dest).await?;
        if let Err(e) = self.s3_copy_objects(&source, from, to).await {
            self.s3_undo(&targets, aside).await;
            return Err(e.into());
        }
        if let Err(e) = txn.commit().await {
            self.s3_keep_aside(aside);
            return Err(e.into());
        }
        if let Some(aside) = &aside {
            self.s3_drop_aside(aside).await;
        }
        remove_thumbnails(db, &orphans).await;
        queue::wake();
        Ok(())
    }

    /// Fail early, without locks: the source must exist, and an existing
    /// destination needs `overwrite` (both checked again under the lock).
    async fn s3_precheck_pair(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> Result<(), WriteError> {
        if find_row(db, self.model.id, from).await?.is_none() {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        if !overwrite && find_row(db, self.model.id, to).await?.is_some() {
            return Err(already_exists());
        }
        Ok(())
    }

    /// Under the destination's lock: an existing destination is
    /// `AlreadyExists` unless `overwrite`, which deletes its rows in the
    /// move's transaction (its objects are set aside by the caller).
    ///
    /// The destination's advisory lock is taken even when its row exists
    /// (`lock_path_row` then takes only the row lock): a pending
    /// [`Storage::s3_cleanup`] of a removed path below `to` holds it, so
    /// it never deletes an object this move is about to copy there — and
    /// a cleanup starting later waits and sees the committed rows.
    async fn s3_take_destination<C: sea_orm::ConnectionTrait>(
        &self,
        txn: &C,
        to: &str,
        overwrite: bool,
    ) -> Result<Vec<Deleted>, WriteError> {
        lock_path(txn, self.model.id, to).await?;
        if find_row(txn, self.model.id, to).await?.is_none() {
            return Ok(Vec::new());
        }
        if !overwrite {
            return Err(already_exists());
        }
        Ok(self.delete_subtree(txn, to).await?)
    }

    /// Copy the file objects of `subtree` (rows under `from`) to their keys
    /// under `to`.
    async fn s3_copy_objects(
        &self,
        subtree: &[entry::Model],
        from: &str,
        to: &str,
    ) -> io::Result<()> {
        let client = self.s3_client()?;
        for row in files(subtree) {
            let dst = client.key(&moved(&row.path, from, to));
            copy(client, &client.key(&row.path), &dst, row.size).await?;
        }
        Ok(())
    }
}

/// The file rows of `rows`: the only ones with an object.
fn files(rows: &[entry::Model]) -> impl Iterator<Item = &entry::Model> {
    rows.iter().filter(|r| r.entry_type == EntryType::File)
}

/// The rows at `path` and below, parents first; `lock` is appended (a
/// row-locking clause or nothing).
async fn subtree<C: sea_orm::ConnectionTrait>(
    db: &C,
    storage_id: Uuid,
    path: &str,
    lock: &'static str,
) -> Result<Vec<entry::Model>, sea_orm::DbErr> {
    let sql = format!(
        "SELECT * FROM entry WHERE storage_id = $1 \
             AND (path = $2 OR path LIKE $3 ESCAPE '\\') \
         ORDER BY path COLLATE \"C\"{lock}"
    );
    entry::Model::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [
            storage_id.into(),
            path.into(),
            descendants_pattern(path).into(),
        ],
    ))
    .all(db)
    .await
}

#[cfg(test)]
mod tests {
    #[test]
    fn moved_paths_keep_their_tail() {
        assert_eq!(super::moved("a/b/c.jpg", "a/b", "x"), "x/c.jpg");
        assert_eq!(super::moved("a", "a", "z/y"), "z/y");
    }
}
