//! The single write path (ADR 0011 decisions 2 and 4): every mutation of a
//! storage — from REST, share-scoped REST, DAV, inotify and scan — goes
//! through these methods, which change the filesystem **and** the `entry`
//! rows in one DB transaction, garbage-collect content nobody references any
//! more and enqueue processing. The filesystem operation runs inside the
//! transaction, just before commit, so a failing operation rolls the rows
//! back.

use std::io;
use std::path::{Path, PathBuf};

use futures_util::{Stream, StreamExt};
use sea_orm::{DatabaseConnection, DbErr, TransactionTrait};
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncWriteExt;

use super::Storage;
use super::rows::{NewRow, gc_hashes, norm, parent_of, remove_thumbnails, row_for_update};
use crate::entity::entry::{self, EntryType};
use crate::job::queue;

/// Name prefix of in-flight uploads (temp file next to the target). The
/// reconcilers (inotify, scan) skip such names.
pub const TMP_PREFIX: &str = ".byteburrow-upload-";

/// Whether the last component of `path` is an in-flight upload.
pub fn is_temp_name(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.starts_with(TMP_PREFIX))
}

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

fn invalid(msg: &str) -> WriteError {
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
/// Memory use is one chunk, whatever the body size.
async fn write_hashed<S, B, E>(tmp: &Path, mut body: S) -> io::Result<Vec<u8>>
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
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(io::Error::other)?;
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
    /// processing is enqueued. Missing parent directories are created.
    pub async fn put<S, B, E>(
        &self,
        db: &DatabaseConnection,
        path: &str,
        body: S,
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

        let tmp = dir.join(format!("{TMP_PREFIX}{}", uuid::Uuid::new_v4()));
        let result = match write_hashed(&tmp, body).await {
            Ok(hash) => self.commit_put(db, rel, &tmp, &full, hash).await,
            Err(e) => Err(e.into()),
        };
        if result.is_err() {
            let _ = fs::remove_file(&tmp).await;
        }
        result
    }

    /// [`Self::put`] for an in-memory body (empty files, DAV markers).
    pub async fn put_bytes(
        &self,
        db: &DatabaseConnection,
        path: &str,
        data: &[u8],
    ) -> Result<entry::Model, WriteError> {
        let body = futures_util::stream::iter([Ok::<_, io::Error>(data)]);
        self.put(db, path, body).await
    }

    async fn commit_put(
        &self,
        db: &DatabaseConnection,
        rel: &str,
        tmp: &Path,
        full: &Path,
        hash: Vec<u8>,
    ) -> Result<entry::Model, WriteError> {
        let stat = super::entry_stat(&fs::metadata(tmp).await?);
        let txn = db.begin().await?;
        let parent_id = self.ensure_ancestors(&txn, rel).await?;
        let old = row_for_update(&txn, self.model.id, rel).await?;
        let stale: Vec<Vec<u8>> = old
            .and_then(|o| o.hash)
            .filter(|h| *h != hash)
            .into_iter()
            .collect();
        let row = self
            .upsert_row(
                &txn,
                NewRow {
                    path: rel,
                    parent_id,
                    entry_type: EntryType::File,
                    size: stat.size as i64,
                    modified_at: stat.modified_at.naive_utc(),
                    hash: Some(hash.clone()),
                },
            )
            .await?;
        fs::rename(tmp, full).await?;
        let orphans = gc_hashes(&txn, stale).await?;
        queue::enqueue_content(&txn, &hash).await?;
        txn.commit().await?;
        remove_thumbnails(&orphans).await;
        queue::wake();
        Ok(row)
    }

    /// Create a directory (and missing ancestors) with its rows.
    pub async fn mkdir(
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
        let old = row_for_update(&txn, self.model.id, rel).await?;
        let stale: Vec<Vec<u8>> = old.and_then(|o| o.hash).into_iter().collect();
        let row = self
            .upsert_row(
                &txn,
                NewRow {
                    path: rel,
                    parent_id,
                    entry_type: EntryType::Directory,
                    size: 0,
                    modified_at: stat.modified_at.naive_utc(),
                    hash: None,
                },
            )
            .await?;
        let orphans = gc_hashes(&txn, stale).await?;
        txn.commit().await?;
        remove_thumbnails(&orphans).await;
        Ok(row)
    }

    /// Remove a file or a directory tree with its rows; content no other
    /// entry references is garbage-collected.
    pub async fn remove(&self, db: &DatabaseConnection, path: &str) -> Result<(), WriteError> {
        let rel = norm(path);
        if rel.is_empty() {
            return Err(invalid("cannot remove the storage root"));
        }
        // Resolving canonically checks containment; the removal itself acts
        // on the lexical path so a symlink is removed, not its target.
        self.resolve_safe_path(rel).await?;
        let full = self.resolve_safe_path_lexical(rel).await?;
        let txn = db.begin().await?;
        let hashes = self.delete_rows(&txn, rel).await?;
        remove_fs(&full).await?;
        let orphans = gc_hashes(&txn, hashes).await?;
        txn.commit().await?;
        remove_thumbnails(&orphans).await;
        Ok(())
    }

    /// Rename/move `from` to `to` (replacing what is there). The rows keep
    /// their ids, so shares, owners and flags survive; a directory's subtree
    /// is rewritten in one statement.
    pub async fn rename(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
    ) -> Result<(), WriteError> {
        let (from, to) = (norm(from), norm(to));
        check_pair(from, to)?;
        if from == to {
            return Ok(());
        }
        let (_, src_stat) = self.resolve_entry(from).await?;
        let src_full = self.resolve_safe_path_lexical(from).await?;
        let dst_full = self.prepare_destination(to).await?;
        let dst_stat = self.stat_entry(to).await.ok();

        let txn = db.begin().await?;
        let parent_id = self.ensure_ancestors(&txn, to).await?;
        let row = row_for_update(&txn, self.model.id, from).await?;
        let mut stale = Vec::new();
        if let Some(dst) = dst_stat {
            stale = self.delete_rows(&txn, to).await?;
            // A file replaces a file atomically; anything involving a
            // directory needs the destination gone first.
            if dst.is_dir() || src_stat.is_dir() {
                remove_fs(&dst_full).await?;
            }
        }
        fs::rename(&src_full, &dst_full).await?;
        let rehash = match row {
            Some(row) => {
                self.move_rows(&txn, row.id, from, to, parent_id).await?;
                false
            }
            // Untracked source: index the destination like a new path.
            None => self.track(&txn, to, parent_id).await?,
        };
        let orphans = gc_hashes(&txn, stale).await?;
        txn.commit().await?;
        remove_thumbnails(&orphans).await;
        if rehash {
            queue::wake();
        }
        Ok(())
    }

    /// Lexical destination path with its parent directory created.
    pub(super) async fn prepare_destination(&self, to: &str) -> Result<PathBuf, WriteError> {
        let dst_full = self.resolve_safe_path_lexical(to).await?;
        if let Some(parent) = dst_full.parent() {
            fs::create_dir_all(parent).await?;
        }
        if let Some(parent) = parent_of(to) {
            self.resolve_safe_path(parent).await?;
        }
        Ok(dst_full)
    }
}

/// Reject root, temp names and moving a directory into itself.
pub(super) fn check_pair(from: &str, to: &str) -> Result<(), WriteError> {
    if from.is_empty() || to.is_empty() {
        return Err(invalid("the storage root cannot be moved or replaced"));
    }
    if is_temp_name(to) {
        return Err(invalid("reserved file name"));
    }
    if to.starts_with(&format!("{from}/")) {
        return Err(invalid("cannot move or copy a directory into itself"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_names_are_recognized_by_last_component() {
        assert!(is_temp_name(".byteburrow-upload-123"));
        assert!(is_temp_name("a/b/.byteburrow-upload-x"));
        assert!(!is_temp_name(".byteburrow-upload-dir/file"));
        assert!(!is_temp_name("photo.jpg"));
    }

    #[test]
    fn check_pair_rejects_root_and_self_nesting() {
        assert!(check_pair("", "x").is_err());
        assert!(check_pair("a", "").is_err());
        assert!(check_pair("a", "a/b").is_err());
        assert!(check_pair("a", "ab").is_ok());
        assert!(check_pair("a", ".byteburrow-upload-1").is_err());
    }

    #[tokio::test]
    async fn write_hashed_streams_chunks_and_hashes_them() {
        let dir = std::env::temp_dir().join(format!("bb_write_hashed_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let tmp = dir.join("t");
        let chunks: Vec<Result<&[u8], io::Error>> = vec![Ok(b"hello "), Ok(b"world")];
        let hash = write_hashed(&tmp, futures_util::stream::iter(chunks))
            .await
            .unwrap();
        assert_eq!(hash, Sha256::digest(b"hello world").to_vec());
        assert_eq!(fs::read(&tmp).await.unwrap(), b"hello world");
        // A failing body surfaces as an io error.
        let bad: Vec<Result<&[u8], io::Error>> = vec![Err(io::Error::other("client gone"))];
        assert!(
            write_hashed(&dir.join("u"), futures_util::stream::iter(bad))
                .await
                .is_err()
        );
        fs::remove_dir_all(&dir).await.unwrap();
    }
}
