//! `rename` and `copy` of an S3 storage (ADR 0021 decision 5): per-object
//! server-side copies, not atomic. Inside the transaction — rows written,
//! locks held — every object of the source subtree is copied to its new
//! key; the transaction commits; a move then deletes the old keys
//! ([`Storage::s3_cleanup`]). A failure before commit leaves the old state
//! (the stray copies are cleaned up best-effort, and a retry overwrites
//! them). `overwrite` removes the destination first, as its own operation,
//! so copies never land on live objects.

use sea_orm::{DatabaseConnection, DbBackend, Statement, TransactionTrait};
use std::collections::HashMap;
use std::io;
use uuid::Uuid;

use super::upload::copy;
use super::write::now;
use crate::entity::entry::{self, EntryType};
use crate::job::queue;
use crate::storage::rename::check_pair;
use crate::storage::rows::{NewRow, descendants_pattern, find_row, lock_path_row, norm, parent_of};
use crate::storage::write::{WriteError, already_exists};
use crate::storage::{SNIFF_LEN, Storage, detect, same_extension};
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
    ) -> Result<(), WriteError> {
        let (from, to) = (norm(from), norm(to));
        check_pair(from, to)?;
        if from == to {
            return Ok(());
        }
        self.s3_free_destination(db, from, to, overwrite).await?;
        let txn = db.begin().await?;
        let (parent_id, created) = self.ensure_ancestors_created(&txn, to).await?;
        self.s3_require_dirs(&txn, to).await?;
        let row = self.lock_pair(&txn, from, to).await?;
        let row = row.ok_or_else(|| WriteError::Io(io::ErrorKind::NotFound.into()))?;
        if find_row(&txn, self.model.id, to).await?.is_some() {
            return Err(already_exists());
        }
        let subtree = subtree(&txn, self.model.id, from).await?;
        self.move_rows(&txn, row.id, from, to, parent_id).await?;
        let queued = self.retype_moved(&txn, &row, &[], to, from).await?;
        let targets: Vec<(bool, String)> = subtree
            .iter()
            .map(|r| (r.is_directory(), moved(&r.path, from, to)))
            .collect();
        if let Err(e) = self.s3_copy_objects(&subtree, from, to, &created).await {
            // Releases the `to` locks before cleanup takes them again.
            let _ = txn.rollback().await;
            self.s3_cleanup(db, targets).await;
            return Err(e.into());
        }
        txn.commit().await?;
        let old = subtree
            .into_iter()
            .map(|r| (r.is_directory(), r.path))
            .collect();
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
        if from == to {
            return Ok(());
        }
        self.s3_free_destination(db, from, to, overwrite).await?;
        let txn = db.begin().await?;
        let (top_parent, created) = self.ensure_ancestors_created(&txn, to).await?;
        self.s3_require_dirs(&txn, to).await?;
        if lock_path_row(&txn, self.model.id, to).await?.is_some() {
            return Err(already_exists());
        }
        let source = subtree(&txn, self.model.id, from).await?;
        if source.is_empty() {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        let hashes: Vec<&[u8]> = source.iter().filter_map(|r| r.hash.as_deref()).collect();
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
                        detect(&dst, &head).to_string()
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
            targets.push((src.is_directory(), dst.clone()));
            ids.insert(dst, row.id);
        }
        if let Err(e) = self.s3_copy_objects(&source, from, to, &created).await {
            // Releases the `to` locks before cleanup takes them again.
            let _ = txn.rollback().await;
            self.s3_cleanup(db, targets).await;
            return Err(e.into());
        }
        txn.commit().await?;
        queue::wake();
        Ok(())
    }

    /// The source must exist; with `overwrite` an existing destination is
    /// removed first (its own transaction), else it is `AlreadyExists`
    /// (checked again under the lock).
    async fn s3_free_destination(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> Result<(), WriteError> {
        if find_row(db, self.model.id, from).await?.is_none() {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        if find_row(db, self.model.id, to).await?.is_none() {
            return Ok(());
        }
        if !overwrite {
            return Err(already_exists());
        }
        match self.s3_remove(db, to).await {
            Err(WriteError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Copy the objects of `subtree` (rows under `from`) to their keys under
    /// `to` and write the markers of its directories and of `created`.
    async fn s3_copy_objects(
        &self,
        subtree: &[entry::Model],
        from: &str,
        to: &str,
        created: &[String],
    ) -> io::Result<()> {
        let client = self.s3_client()?;
        self.s3_markers(created).await?;
        for row in subtree {
            let dst = moved(&row.path, from, to);
            match row.entry_type {
                EntryType::File => {
                    copy(client, &client.path(&row.path), &client.path(&dst)).await?
                }
                EntryType::Directory => client.put_marker(&dst).await?,
                EntryType::Symlink => {}
            }
        }
        Ok(())
    }
}

/// The rows at `path` and below, parents first.
async fn subtree<C: sea_orm::ConnectionTrait>(
    db: &C,
    storage_id: Uuid,
    path: &str,
) -> Result<Vec<entry::Model>, sea_orm::DbErr> {
    entry::Model::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT * FROM entry WHERE storage_id = $1 \
             AND (path = $2 OR path LIKE $3 ESCAPE '\\') \
         ORDER BY path COLLATE \"C\"",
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
