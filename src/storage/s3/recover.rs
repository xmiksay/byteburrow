//! Recovery of set-aside objects at `serve` startup (ADR 0021 decision 5,
//! amendment 2026-12-31). A crash after an overwriting rename/copy set the
//! destination's objects aside (`aside.rs`) but before its transaction
//! ended leaves the rows of the destination (rolled back) while their
//! objects exist only under `<prefix>/.byteburrow-upload-ow-{uuid}/`. Each
//! such object whose path still has a file row of the object's size and
//! hash is copied back to its key (its ancestors' markers rewritten) and
//! deleted from the temp prefix; then every directory row under the
//! restored destination gets its marker back (the set-aside deleted them,
//! and the rows are the tree — no manifest). Anything else — the move
//! committed after all, or the file was written again since — is left
//! where it is and logged (docs/s3-storage.md). An object that fails (a
//! transient S3 or DB error) is logged and skipped; the next start retries
//! it.

use futures_util::StreamExt;
use sea_orm::{
    ColumnTrait, DatabaseConnection, DbBackend, EntityTrait, FromQueryResult, QueryFilter,
    Statement,
};
use sha2::{Digest, Sha256};
use std::io;

use super::aside::in_use;
use super::upload::copy;
use super::{Client, delete_all};
use crate::entity::storage::{self, StorageBackend};
use crate::storage::rows::{descendants_pattern, find_row, lock_path_row, parent_of};
use crate::storage::write::WriteError;
use crate::storage::{Storage, TMP_PREFIX};

/// Recover the set-aside objects of every S3 storage, in the background
/// (a storage that cannot be reached is logged and skipped).
pub fn spawn_recover(db: DatabaseConnection) {
    tokio::spawn(async move {
        let storages = match storage::Entity::find()
            .filter(storage::Column::Backend.eq(StorageBackend::S3))
            .all(&db)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "Listing S3 storages for set-aside recovery failed");
                return;
            }
        };
        for model in storages {
            let storage = Storage::open(model, &db);
            if let Err(e) = storage.s3_recover_asides(&db).await {
                tracing::warn!(storage = %storage.model.id, error = %e,
                    "Recovering set-aside S3 objects failed");
            }
        }
    });
}

/// The storage path key `key` names below the set-aside root whose
/// listing prefix is `base` (`<root key>/`); `None` for anything else
/// (another prefix, a marker).
fn original_path(base: &str, key: &str) -> Option<String> {
    let rel = key.strip_prefix(base)?;
    (!rel.is_empty() && !rel.ends_with('/')).then(|| rel.to_string())
}

/// The deepest directory holding every one of `paths` (`None`: the
/// storage root, or no paths).
fn common_dir<'a>(paths: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut common: Option<Vec<&str>> = None;
    for path in paths {
        let dir: Vec<&str> = parent_of(path)
            .map(|d| d.split('/').collect())
            .unwrap_or_default();
        common = Some(match common {
            None => dir,
            Some(c) => c
                .iter()
                .zip(&dir)
                .take_while(|(a, b)| a == b)
                .map(|(a, _)| *a)
                .collect(),
        });
    }
    common.filter(|c| !c.is_empty()).map(|c| c.join("/"))
}

impl Storage {
    /// Recover every leftover set-aside root of this storage; returns how
    /// many objects were restored. A root that cannot be listed is logged
    /// and skipped.
    pub async fn s3_recover_asides(&self, db: &DatabaseConnection) -> io::Result<usize> {
        let client = self.s3_client()?;
        let listed = byteburrow_s3::list_dirs(client.s3(), &client.dir_prefix("")).await?;
        let prefix = format!("{TMP_PREFIX}ow-");
        let roots: Vec<String> = listed
            .into_iter()
            .filter(|name| name.starts_with(&prefix) && !in_use(name))
            .collect();
        let mut restored = 0;
        for root in &roots {
            match self.s3_recover_root(db, client, root).await {
                Ok(n) => restored += n,
                Err(e) => tracing::warn!(storage = %self.model.id, root, error = %e,
                    "Recovering a set-aside S3 root failed; retried at the next start"),
            }
        }
        Ok(restored)
    }

    async fn s3_recover_root(
        &self,
        db: &DatabaseConnection,
        client: &Client,
        root: &str,
    ) -> io::Result<usize> {
        let base = client.dir_prefix(root);
        let objects: Vec<(byteburrow_s3::ObjectMeta, String)> =
            byteburrow_s3::list_all(client.s3(), &base)
                .await?
                .into_iter()
                .filter_map(|m| {
                    let rel = original_path(&base, &m.key)
                        .filter(|rel| client.key(&format!("{root}/{rel}")) == m.key)?;
                    Some((m, rel))
                })
                .collect();
        // Before any restore rewrites the ancestors' markers.
        let top = unmarked_top(client, common_dir(objects.iter().map(|(_, r)| r.as_str()))).await;
        let (mut restored, mut kept, mut failed) = (0, 0, 0);
        for (backup, rel) in &objects {
            match self.s3_restore_one(db, client, backup, rel).await {
                Ok(true) => restored += 1,
                Ok(false) => kept += 1,
                Err(e) => {
                    failed += 1;
                    tracing::warn!(storage = %self.model.id, key = %backup.key, error = %e,
                        "Restoring a set-aside S3 object failed; retried at the next start");
                }
            }
        }
        if restored > 0 {
            tracing::warn!(storage = %self.model.id, root, restored,
                "Restored S3 objects set aside by an overwrite interrupted by a crash");
            match top {
                Ok(Some(top)) => self.s3_restore_markers(db, client, &top).await,
                Ok(None) => {}
                Err(e) => tracing::warn!(storage = %self.model.id, root, error = %e,
                    "Finding the directories of a restored S3 overwrite failed; \
                     their markers are not rewritten"),
            }
        }
        if kept > 0 {
            tracing::warn!(storage = %self.model.id, root, kept,
                "Set-aside S3 objects no entry claims are kept under the temp prefix \
                 (see docs/s3-storage.md)");
        }
        if failed > 0 {
            tracing::warn!(storage = %self.model.id, root, failed,
                "Set-aside S3 objects could not be restored now");
        }
        Ok(restored)
    }

    /// Put backup `backup` back at `rel` when `rel`'s file row has its size
    /// and hash; whether it did. The size is compared and the backup hashed
    /// before the transaction; the row is checked again under the path's
    /// lock, so a concurrent write of `rel` either went first (another
    /// hash: kept) or waits.
    async fn s3_restore_one(
        &self,
        db: &DatabaseConnection,
        client: &Client,
        backup: &byteburrow_s3::ObjectMeta,
        rel: &str,
    ) -> Result<bool, WriteError> {
        let claimed = |row: &crate::entity::entry::Model| {
            row.is_file() && u64::try_from(row.size).ok() == Some(backup.size)
        };
        if !find_row(db, self.model.id, rel)
            .await?
            .is_some_and(|r| claimed(&r))
        {
            return Ok(false);
        }
        let hash = hash_of(client, &backup.key).await?;
        let txn = self.begin_write(db).await?;
        let Some(row) = lock_path_row(&txn, self.model.id, rel).await? else {
            return Ok(false);
        };
        if !claimed(&row) || row.hash.as_deref() != Some(&hash[..]) {
            return Ok(false);
        }
        let mut at = parent_of(rel);
        while let Some(dir) = at {
            client.put_marker(dir).await?;
            at = parent_of(dir);
        }
        copy(client, &backup.key, &client.key(rel), row.size).await?;
        txn.commit().await?;
        delete_all(client, vec![backup.key.clone()]).await?;
        Ok(true)
    }

    /// Write the marker of directory `top` and of every directory row
    /// below it — the set-aside deleted them all — under share locks on
    /// those rows (parents first, as `delete_subtree` locks), so a
    /// concurrent remove waits and its cleanup sees no row. Logged on
    /// failure.
    async fn s3_restore_markers(&self, db: &DatabaseConnection, client: &Client, top: &str) {
        #[derive(FromQueryResult)]
        struct Dir {
            path: String,
        }
        let written = async {
            let txn = self.begin_write(db).await?;
            let dirs = Dir::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT path FROM entry WHERE storage_id = $1 AND entry_type = 'directory' \
                     AND (path = $2 OR path LIKE $3 ESCAPE '\\') \
                 ORDER BY path COLLATE \"C\" FOR SHARE",
                [
                    self.model.id.into(),
                    top.into(),
                    descendants_pattern(top).into(),
                ],
            ))
            .all(&txn)
            .await?;
            for dir in &dirs {
                client.put_marker(&dir.path).await?;
            }
            txn.commit().await?;
            Result::<usize, WriteError>::Ok(dirs.len())
        }
        .await;
        match written {
            Ok(n) => tracing::info!(storage = %self.model.id, top, markers = n,
                "Rewrote the directory markers of a restored S3 overwrite"),
            Err(e) => tracing::warn!(storage = %self.model.id, top, error = %e,
                "Rewriting the directory markers of a restored S3 overwrite failed"),
        }
    }
}

/// The highest directory from `dir` upwards that has no marker: the root
/// of an overwritten destination directory (its markers were all deleted;
/// its parent's never were). `None` when `dir` has its marker — the
/// destination was a file, no directory was set aside.
async fn unmarked_top(client: &Client, dir: Option<String>) -> io::Result<Option<String>> {
    let mut top = None;
    let mut at = dir;
    while let Some(d) = at {
        if has_marker(client, &d).await? {
            break;
        }
        at = parent_of(&d).map(str::to_string);
        top = Some(d);
    }
    Ok(top)
}

async fn has_marker(client: &Client, dir: &str) -> io::Result<bool> {
    match client.s3().head_object(&client.dir_prefix(dir)).await {
        Ok(_) => Ok(true),
        Err(e) if e.is_not_found() => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// SHA-256 of the object at `key`.
async fn hash_of(client: &Client, key: &str) -> io::Result<[u8; 32]> {
    let mut stream = client.s3().get_object(key, None).await?.body;
    let mut hasher = Sha256::new();
    while let Some(chunk) = stream.next().await {
        hasher.update(chunk?);
    }
    Ok(hasher.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_keys_map_back_to_their_storage_path() {
        let base = "pre/.byteburrow-upload-ow-1/";
        let key = "pre/.byteburrow-upload-ow-1/a b/100%.txt";
        assert_eq!(original_path(base, key).as_deref(), Some("a b/100%.txt"));
        assert_eq!(original_path(base, base), None);
        assert_eq!(original_path(base, "pre/.byteburrow-upload-ow-1/d/"), None);
        assert_eq!(original_path(base, "pre/x"), None);
    }

    #[test]
    fn the_common_directory_holds_every_path() {
        assert_eq!(common_dir(["t/a/x", "t/b/y"]).as_deref(), Some("t"));
        assert_eq!(common_dir(["t/a/x", "t/a/y"]).as_deref(), Some("t/a"));
        assert_eq!(common_dir(["t/x"]).as_deref(), Some("t"));
        assert_eq!(common_dir(["tt/x", "t/y"]), None);
        assert_eq!(common_dir(["x"]), None);
        assert_eq!(common_dir(Vec::<&str>::new()), None);
    }
}
