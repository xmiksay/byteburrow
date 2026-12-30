//! Recovery of set-aside objects at `serve` startup (ADR 0021 decision 5).
//! A crash after an overwriting rename/copy set the destination's objects
//! aside (`aside.rs`) but before its transaction ended leaves the rows of
//! the destination (rolled back) while their objects exist only under
//! `<prefix>/.byteburrow-upload-ow-{uuid}/`. Each such object whose path
//! still has a file row with the object's hash is copied back to its key
//! (its ancestors' markers rewritten) and deleted from the temp prefix.
//! Anything else — the move committed after all, or the file was written
//! again since — is left where it is and logged (docs/s3-storage.md).

use futures_util::{StreamExt, TryStreamExt};
use object_store::path::Path as ObjectPath;
use object_store::{ObjectStore, ObjectStoreExt};
use percent_encoding::percent_decode_str;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, TransactionTrait};
use sha2::{Digest, Sha256};
use std::io;

use super::aside::in_use;
use super::upload::copy;
use super::{Client, delete_all, io_err};
use crate::entity::storage::{self, StorageBackend};
use crate::storage::rows::{lock_path_row, parent_of};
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

/// The storage path `location` names below set-aside root `base`, decoded
/// (`object_store` percent-encodes some characters of each segment).
fn original_path(base: &ObjectPath, location: &ObjectPath) -> Option<String> {
    let parts: Option<Vec<String>> = location
        .prefix_match(base)?
        .map(|p| {
            percent_decode_str(p.as_ref())
                .decode_utf8()
                .ok()
                .map(|s| s.into_owned())
        })
        .collect();
    parts.filter(|p| !p.is_empty()).map(|p| p.join("/"))
}

impl Storage {
    /// Recover every leftover set-aside root of this storage; returns how
    /// many objects were restored.
    pub async fn s3_recover_asides(&self, db: &DatabaseConnection) -> io::Result<usize> {
        let client = self.s3_client()?;
        let listed = client
            .store()
            .list_with_delimiter(Some(&client.path("")))
            .await
            .map_err(io_err)?;
        let prefix = format!("{TMP_PREFIX}ow-");
        let roots: Vec<String> = listed
            .common_prefixes
            .iter()
            .filter_map(|p| p.filename().map(str::to_string))
            .filter(|name| name.starts_with(&prefix) && !in_use(name))
            .collect();
        let mut restored = 0;
        for root in &roots {
            restored += self.s3_recover_root(db, client, root).await?;
        }
        Ok(restored)
    }

    async fn s3_recover_root(
        &self,
        db: &DatabaseConnection,
        client: &Client,
        root: &str,
    ) -> io::Result<usize> {
        let base = client.path(root);
        let objects: Vec<ObjectPath> = client
            .store()
            .list(Some(&base))
            .map_ok(|m| m.location)
            .try_collect()
            .await
            .map_err(io_err)?;
        let (mut restored, mut kept) = (0, 0);
        for location in objects {
            let rel = original_path(&base, &location)
                .filter(|rel| client.path(&format!("{root}/{rel}")) == location);
            let done = match rel {
                Some(rel) => self
                    .s3_restore_one(db, client, &location, &rel)
                    .await
                    .map_err(|e| match e {
                        WriteError::Io(e) => e,
                        WriteError::Db(e) => io::Error::other(e),
                    })?,
                None => false,
            };
            match done {
                true => restored += 1,
                false => kept += 1,
            }
        }
        if restored > 0 {
            tracing::warn!(storage = %self.model.id, root, restored,
                "Restored S3 objects set aside by an overwrite interrupted by a crash");
        }
        if kept > 0 {
            tracing::warn!(storage = %self.model.id, root, kept,
                "Set-aside S3 objects no entry claims are kept under the temp prefix \
                 (see docs/s3-storage.md)");
        }
        Ok(restored)
    }

    /// Put backup `backup` back at `rel` when `rel`'s file row carries its
    /// hash; whether it did. Under the path's lock, so a concurrent write
    /// of `rel` either went first (another hash: kept) or waits.
    async fn s3_restore_one(
        &self,
        db: &DatabaseConnection,
        client: &Client,
        backup: &ObjectPath,
        rel: &str,
    ) -> Result<bool, WriteError> {
        let txn = db.begin().await?;
        let Some(row) = lock_path_row(&txn, self.model.id, rel).await? else {
            return Ok(false);
        };
        if !row.is_file() || row.hash.as_deref() != Some(&hash_of(client, backup).await?[..]) {
            return Ok(false);
        }
        let mut at = parent_of(rel);
        while let Some(dir) = at {
            client.put_marker(dir).await?;
            at = parent_of(dir);
        }
        copy(client, backup, &client.path(rel)).await?;
        txn.commit().await?;
        delete_all(client, vec![backup.clone()]).await?;
        Ok(true)
    }
}

/// SHA-256 of the object at `location`.
async fn hash_of(client: &Client, location: &ObjectPath) -> io::Result<[u8; 32]> {
    let got = client.store().get(location).await.map_err(io_err)?;
    let mut stream = got.into_stream();
    let mut hasher = Sha256::new();
    while let Some(chunk) = stream.next().await {
        hasher.update(chunk.map_err(io_err)?);
    }
    Ok(hasher.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_keys_map_back_to_their_storage_path() {
        let base = ObjectPath::from_iter(["pre", ".byteburrow-upload-ow-1"]);
        let key = ObjectPath::from_iter(["pre", ".byteburrow-upload-ow-1", "a b", "100%.txt"]);
        assert_eq!(original_path(&base, &key).as_deref(), Some("a b/100%.txt"));
        assert_eq!(original_path(&base, &base), None);
        let other = ObjectPath::from_iter(["pre", "x"]);
        assert_eq!(original_path(&base, &other), None);
    }
}
