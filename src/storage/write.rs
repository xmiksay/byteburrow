//! The single write path (ADR 0011 decisions 2 and 4): every mutation of a
//! storage — from REST, share-scoped REST, DAV, inotify and scan — goes
//! through these methods, which change the filesystem **and** the `entry`
//! rows in one DB transaction, garbage-collect content nobody references any
//! more and enqueue processing. Every DB statement runs first; the
//! filesystem operation is the last step inside the transaction, right
//! before commit, so neither a failing statement (a constraint, a deadlock)
//! nor a failing filesystem operation leaves the disk and the rows apart.
//! The transactional part runs detached ([`Storage::detached`]): a dropped
//! request future (client disconnect) cannot cancel it between the
//! filesystem step and the commit.

use std::future::Future;
use std::io;
use std::path::Path;

use futures_util::{Stream, StreamExt};
use sea_orm::{DatabaseConnection, DbErr, TransactionTrait};
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncWriteExt;

use super::Storage;
use super::gc::{gc_hashes, remove_thumbnails};
use super::rows::{NewRow, find_row, lock_path_row, norm, parent_of};
use super::temp::{TempGuard, is_temp_name, temp_path};
use crate::entity::entry::{self, EntryType};
use crate::job::queue;

/// A failed write: filesystem (mapped to 4xx/5xx by the caller) or database.
#[derive(Debug)]
pub enum WriteError {
    Io(io::Error),
    Db(DbErr),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Db(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Db(e) => Some(e),
        }
    }
}

impl From<io::Error> for WriteError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<DbErr> for WriteError {
    fn from(e: DbErr) -> Self {
        Self::Db(e)
    }
}

pub(super) fn invalid(msg: &str) -> WriteError {
    WriteError::Io(io::Error::new(io::ErrorKind::InvalidInput, msg.to_string()))
}

/// Remove a file, symlink or whole directory at `path` (a symlink itself,
/// never its target).
pub(super) async fn remove_fs(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path).await?.is_dir() {
        fs::remove_dir_all(path).await
    } else {
        fs::remove_file(path).await
    }
}

/// Stream `body` into a new file at `tmp`, hashing on the fly, then fsync.
/// Memory use is one chunk, whatever the body size. A body longer than
/// `max_bytes` fails with [`io::ErrorKind::FileTooLarge`] (413).
async fn write_hashed<S, B, E>(tmp: &Path, mut body: S, max_bytes: u64) -> io::Result<Vec<u8>>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)
        .await?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(io::Error::other)?;
        written = written.saturating_add(chunk.as_ref().len() as u64);
        if written > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("upload exceeds {max_bytes} bytes"),
            ));
        }
        hasher.update(chunk.as_ref());
        file.write_all(chunk.as_ref()).await?;
    }
    file.flush().await?;
    file.sync_all().await?;
    Ok(hasher.finalize().to_vec())
}

impl Storage {
    /// Write a file from a byte stream: streamed to a temp file in the
    /// target directory while computing SHA-256, fsynced, renamed into place
    /// and recorded (with its hash) in one transaction; the content's
    /// processing is enqueued. Missing parent directories are created. A
    /// body over `max_bytes` is refused ([`io::ErrorKind::FileTooLarge`]).
    pub async fn put<S, B, E>(
        &self,
        db: &DatabaseConnection,
        path: &str,
        body: S,
        max_bytes: u64,
    ) -> Result<entry::Model, WriteError>
    where
        S: Stream<Item = Result<B, E>> + Unpin,
        B: AsRef<[u8]>,
        E: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let rel = norm(path);
        if rel.is_empty() || is_temp_name(rel) {
            return Err(invalid("not a writable file path"));
        }
        let full = self.resolve_safe_path_lexical(rel).await?;
        let dir = full
            .parent()
            .ok_or_else(|| invalid("no parent directory"))?
            .to_path_buf();
        fs::create_dir_all(&dir).await?;
        // Containment re-check now that the directory exists (a symlinked
        // ancestor must not lead out of the storage).
        if let Some(parent) = parent_of(rel) {
            self.resolve_safe_path(parent).await?;
        }

        // The guard removes the temp file on failure and when this future is
        // dropped mid-way (client disconnect, shutdown).
        let tmp = TempGuard::new(temp_path(&dir));
        let hash = write_hashed(tmp.path(), body, max_bytes).await?;
        let rel = rel.to_string();
        self.detached(db, |s, db| async move {
            s.commit_put(&db, &rel, tmp, &full, hash).await
        })
        .await
    }

    /// [`Self::put`] for an in-memory body (empty files, DAV markers).
    pub async fn put_bytes(
        &self,
        db: &DatabaseConnection,
        path: &str,
        data: &[u8],
    ) -> Result<entry::Model, WriteError> {
        let body = futures_util::stream::iter([Ok::<_, io::Error>(data)]);
        self.put(db, path, body, u64::MAX).await
    }

    async fn commit_put(
        &self,
        db: &DatabaseConnection,
        rel: &str,
        mut tmp: TempGuard,
        full: &Path,
        hash: Vec<u8>,
    ) -> Result<entry::Model, WriteError> {
        let stat = super::entry_stat(&fs::metadata(tmp.path()).await?);
        let header = super::read_prefix(tmp.path(), super::SNIFF_LEN).await?;
        let content_type = super::detect(rel, &header);
        let txn = db.begin().await?;
        let parent_id = self.ensure_ancestors(&txn, rel).await?;
        let old = lock_path_row(&txn, self.model.id, rel).await?;
        let stale: Vec<Vec<u8>> = old
            .and_then(|o| o.hash)
            .filter(|h| *h != hash)
            .into_iter()
            .collect();
        let mut touched: Vec<&[u8]> = stale.iter().map(Vec::as_slice).collect();
        touched.push(&hash);
        queue::lock_hashes(&txn, &touched).await?;
        let row = self
            .upsert_row(
                &txn,
                NewRow {
                    path: rel,
                    parent_id,
                    entry_type: EntryType::File,
                    size: stat.size as i64,
                    modified_at: stat.modified_at,
                    hash: Some(hash.clone()),
                    content_type: Some(content_type),
                },
            )
            .await?;
        let orphans = gc_hashes(&txn, stale).await?;
        queue::enqueue_content(&txn, &hash, content_type).await?;
        fs::rename(tmp.path(), full).await?;
        tmp.disarm();
        txn.commit().await?;
        remove_thumbnails(db, &orphans).await;
        queue::wake();
        Ok(row)
    }

    /// Create a directory (and missing ancestors) with its rows.
    pub async fn mkdir(
        &self,
        db: &DatabaseConnection,
        path: &str,
    ) -> Result<entry::Model, WriteError> {
        let path = path.to_string();
        self.detached(db, |s, db| async move { s.mkdir_now(&db, &path).await })
            .await
    }

    async fn mkdir_now(
        &self,
        db: &DatabaseConnection,
        path: &str,
    ) -> Result<entry::Model, WriteError> {
        let rel = norm(path);
        if rel.is_empty() {
            return Err(invalid("cannot create the storage root"));
        }
        let full = self.resolve_safe_path_lexical(rel).await?;
        fs::create_dir_all(&full).await?;
        let (_, stat) = self.resolve_entry(rel).await?;
        if !stat.is_dir() {
            return Err(WriteError::Io(io::Error::from(
                io::ErrorKind::AlreadyExists,
            )));
        }
        let txn = db.begin().await?;
        let parent_id = self.ensure_ancestors(&txn, rel).await?;
        let old = lock_path_row(&txn, self.model.id, rel).await?;
        let stale: Vec<Vec<u8>> = old.and_then(|o| o.hash).into_iter().collect();
        let row = self
            .upsert_row(
                &txn,
                NewRow {
                    path: rel,
                    parent_id,
                    entry_type: EntryType::Directory,
                    size: 0,
                    modified_at: stat.modified_at,
                    hash: None,
                    content_type: None,
                },
            )
            .await?;
        let orphans = gc_hashes(&txn, stale).await?;
        txn.commit().await?;
        remove_thumbnails(db, &orphans).await;
        Ok(row)
    }

    /// Remove a file or a directory tree with its rows; content no other
    /// entry references is garbage-collected. A dangling symlink is removed
    /// like any file; when nothing is on disk any more (removed outside
    /// ByteBurrow) the rows are forgotten, and only a path with neither is
    /// [`io::ErrorKind::NotFound`].
    pub async fn remove(&self, db: &DatabaseConnection, path: &str) -> Result<(), WriteError> {
        let path = path.to_string();
        self.detached(db, |s, db| async move { s.remove_now(&db, &path).await })
            .await
    }

    async fn remove_now(&self, db: &DatabaseConnection, path: &str) -> Result<(), WriteError> {
        let rel = norm(path);
        if rel.is_empty() {
            return Err(invalid("cannot remove the storage root"));
        }
        // Another upload's temp file or chunk directory: not an entry.
        if is_temp_name(rel) {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        // Containment is checked on the canonical parent; the entry itself is
        // looked at (and removed) lexically, so a symlink — dangling or not —
        // is removed, never its target.
        let full = self.resolve_safe_path_lexical(rel).await?;
        let parent_exists = match parent_of(rel) {
            Some(parent) => not_found_as_none(self.resolve_safe_path(parent).await)?.is_some(),
            None => true,
        };
        let on_disk =
            parent_exists && not_found_as_none(fs::symlink_metadata(&full).await)?.is_some();
        if !on_disk {
            if find_row(db, self.model.id, rel).await?.is_none() {
                return Err(io::Error::from(io::ErrorKind::NotFound).into());
            }
            return self.forget(db, rel).await;
        }
        let txn = db.begin().await?;
        let hashes = self.delete_rows(&txn, rel).await?;
        let orphans = gc_hashes(&txn, hashes).await?;
        remove_fs(&full).await?;
        txn.commit().await?;
        remove_thumbnails(db, &orphans).await;
        Ok(())
    }

    /// Run `op` on a spawned task and wait for it. Once started it runs to
    /// the end even when the caller's future is dropped (a client
    /// disconnect), so the filesystem step and the commit never part.
    pub(super) async fn detached<T, F, Fut>(
        &self,
        db: &DatabaseConnection,
        op: F,
    ) -> Result<T, WriteError>
    where
        F: FnOnce(Storage, DatabaseConnection) -> Fut,
        Fut: Future<Output = Result<T, WriteError>> + Send + 'static,
        T: Send + 'static,
    {
        tokio::spawn(op(self.clone(), db.clone()))
            .await
            .map_err(|e| WriteError::Io(io::Error::other(format!("write task failed: {e}"))))?
    }
}

/// `Ok(None)` for a `NotFound` error.
fn not_found_as_none<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn write_hashed_streams_chunks_and_hashes_them() {
        let dir = std::env::temp_dir().join(format!("bb_write_hashed_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let tmp = dir.join("t");
        let chunks = || -> Vec<Result<&[u8], io::Error>> { vec![Ok(b"hello "), Ok(b"world")] };
        let hash = write_hashed(&tmp, futures_util::stream::iter(chunks()), 11)
            .await
            .unwrap();
        assert_eq!(hash, Sha256::digest(b"hello world").to_vec());
        assert_eq!(fs::read(&tmp).await.unwrap(), b"hello world");
        // A failing body surfaces as an io error.
        let bad: Vec<Result<&[u8], io::Error>> = vec![Err(io::Error::other("client gone"))];
        assert!(
            write_hashed(&dir.join("u"), futures_util::stream::iter(bad), 11)
                .await
                .is_err()
        );
        // One byte over the cap is refused as too large.
        let err = write_hashed(&dir.join("v"), futures_util::stream::iter(chunks()), 10)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::FileTooLarge);
        fs::remove_dir_all(&dir).await.unwrap();
    }
}
