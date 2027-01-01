use std::io;
use uuid::Uuid;

use sea_orm::{
    ColumnTrait, DatabaseConnection, DbBackend, EntityTrait, FromQueryResult, QueryFilter,
    Statement,
};
use sha2::{Digest, Sha256};
use tracing::info;

use super::Storage;
use super::gc::{gc_hashes, remove_thumbnails};
use super::rows::same_stat;
use crate::entity::entry;
use crate::job::queue;

impl Storage {
    /// The `hash` task: re-hash entry `entry_id` after its file changed
    /// outside ByteBurrow, store hash + size + mtime, garbage-collect the
    /// previous content and enqueue the new content's processing. A vanished
    /// entry is done; a file that changes while being hashed is an error so
    /// the task is retried once the writer settles.
    pub async fn rehash_entry(db: &DatabaseConnection, entry_id: Uuid) -> anyhow::Result<()> {
        let Some(row) = entry::Entity::find_by_id(entry_id).one(db).await? else {
            return Ok(());
        };
        if !row.is_file() {
            return Ok(());
        }
        let storage = Storage::find_by_id(db, row.storage_id).await?;
        let before = storage.stat_entry(&row.path).await?;
        let hash = storage.hash_file(&row.path).await?;
        let header = storage
            .read_file_prefix(&row.path, super::SNIFF_LEN)
            .await?;
        let after = storage.stat_entry(&row.path).await?;
        let content_type = super::detect(&row.path, &header, after.size);
        if before != after {
            return Err(io::Error::other("file changed while hashing").into());
        }

        let txn = storage.begin_write(db).await?;
        let Some(current) = entry::Model::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT * FROM entry WHERE id = $1 FOR UPDATE",
            [entry_id.into()],
        ))
        .one(&txn)
        .await?
        else {
            return Ok(());
        };
        if current.path != row.path {
            return Err(io::Error::other("entry moved while hashing").into());
        }
        // Re-check the disk under the row lock: a write-path `put` may have
        // replaced the file (and recorded its hash) since we hashed it.
        let now = storage.stat_entry(&row.path).await?;
        if now != after {
            if current.hash.is_some() && same_stat(&current, &now) {
                return Ok(()); // the row already describes the new content
            }
            return Err(io::Error::other("file changed while hashing").into());
        }
        let stale: Vec<Vec<u8>> = current.hash.filter(|h| *h != hash).into_iter().collect();
        let mut touched: Vec<&[u8]> = stale.iter().map(Vec::as_slice).collect();
        touched.push(&hash);
        queue::lock_hashes(&txn, &touched).await?;
        entry::Entity::update_many()
            .col_expr(entry::Column::Hash, hash.clone().into())
            .col_expr(entry::Column::Size, (after.size as i64).into())
            .col_expr(entry::Column::ModifiedAt, after.modified_at.into())
            .col_expr(entry::Column::ContentType, content_type.into())
            .filter(entry::Column::Id.eq(entry_id))
            .exec(&txn)
            .await?;
        let orphans = gc_hashes(&txn, stale).await?;
        queue::enqueue_content(&txn, &hash, content_type).await?;
        txn.commit().await?;
        remove_thumbnails(db, &orphans).await;
        queue::wake();
        info!(path = %row.path, hash = %hex::encode(&hash), "Hash updated");
        Ok(())
    }

    /// SHA-256 over a file's bytes, streamed from disk (constant memory).
    pub(crate) async fn hash_file(&self, path: &str) -> io::Result<Vec<u8>> {
        use tokio::io::AsyncReadExt;

        if self.is_s3() {
            use futures_util::StreamExt;
            let size = self.stat_entry(path).await?.size;
            let mut stream = self.read_range(path, 0..size).await?;
            let mut hasher = Sha256::new();
            while let Some(chunk) = stream.next().await {
                hasher.update(&chunk?);
            }
            return Ok(hasher.finalize().to_vec());
        }

        let full_path = self.resolve_safe_path(path).await?;
        let mut file = tokio::fs::File::open(&full_path).await?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(hasher.finalize().to_vec())
    }
}
