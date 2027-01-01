//! `Storage::rename` — part of the single write path (`write.rs`).

use std::io;
use std::path::{Path, PathBuf};

use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use tokio::fs;

use super::Storage;
use super::expected::{Expected, gone_is_changed};
use super::gc::{gc_hashes, remove_thumbnails};
use super::rows::{lock_path_row, norm, parent_of};
use super::temp::{is_temp_name, rename_noreplace};
use super::write::{WriteError, invalid, remove_fs};
use crate::entity::entry;
use crate::job::queue;

impl Storage {
    /// Rename/move `from` to `to`. An existing destination is replaced only
    /// with `overwrite` (WebDAV `Overwrite: T`); otherwise it is an
    /// [`io::ErrorKind::AlreadyExists`] error (409). The rows keep their ids,
    /// so shares, owners and flags survive; a directory's subtree is
    /// rewritten in one statement. An untracked source is indexed at `to`
    /// (a directory with its subtree).
    pub async fn rename(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> Result<(), WriteError> {
        let (from, to) = (from.to_string(), to.to_string());
        self.detached(db, move |s, db| async move {
            s.rename_now(&db, &from, &to, overwrite, None).await
        })
        .await
    }

    /// [`Self::rename`]; with `expected` only while `from` still holds
    /// that file ([`Self::rename_expected`]).
    pub(super) async fn rename_now(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
        overwrite: bool,
        expected: Option<&Expected>,
    ) -> Result<(), WriteError> {
        if self.is_s3() {
            return self.s3_rename(db, from, to, overwrite, expected).await;
        }
        let (from, to) = (norm(from), norm(to));
        check_pair(from, to)?;
        if from == to {
            return Ok(());
        }
        let gone = |e: io::Error| gone_is_changed(e.into(), expected);
        let (_, src_stat) = self.resolve_entry(from).await.map_err(gone)?;
        let src_full = self.resolve_safe_path_lexical(from).await.map_err(gone)?;
        let dst_full = self.prepare_destination(to).await?;
        self.destination_stat(to, overwrite).await?; // fail early
        // Before anything is replaced: a rename across filesystems fails
        // with `EXDEV` and is never done as a copy (ADR 0023).
        same_filesystem(&src_full, &dst_full).await?;

        let txn = self.begin_write(db).await?;
        let parent_id = self.ensure_ancestors(&txn, to).await?;
        let row = self.lock_pair(&txn, from, to).await?;
        if let Some(expected) = expected {
            self.check_expected(row.as_ref(), from, expected).await?;
        }
        let row_missing = row.is_none();
        // Re-checked under the destination lock: a put/mkdir/copy creating
        // `to` meanwhile is not silently replaced.
        let dst_stat = self.destination_stat(to, overwrite).await?;
        // Rows at `to` go even when nothing is on disk there: a row of a
        // file deleted outside ByteBurrow would block the move (unique path).
        let mut stale = self.delete_rows(&txn, to).await?;
        let mut queued = false;
        match row {
            Some(row) => {
                self.move_rows(&txn, row.id, from, to, parent_id).await?;
                // Not moved on disk yet: the bytes are still at `from`.
                queued = self.retype_moved(&txn, &row, &stale, to, from).await?;
            }
            // Untracked source: index the destination like a new path. Rows
            // of descendants tracked without it would be left pointing at
            // nothing; the subtree is indexed by a scan after commit.
            None => {
                stale.extend(self.delete_rows(&txn, from).await?);
                self.track(&txn, to, parent_id, &src_stat).await?;
            }
        }
        let orphans = gc_hashes(&txn, stale).await?;
        // The filesystem last, so a failing statement above leaves it as is.
        if let Some(dst) = dst_stat {
            // A file replaces a file atomically; anything involving a
            // directory needs the destination gone first.
            if dst.is_dir() || src_stat.is_dir() {
                remove_fs(&dst_full).await?;
            }
        }
        if overwrite {
            fs::rename(&src_full, &dst_full).await?;
        } else {
            // Nothing was at `to` under the lock; something created there
            // outside ByteBurrow since is never replaced (FTP `RNTO`, ADR 0018).
            rename_noreplace(&src_full, &dst_full).await?;
        }
        txn.commit().await?;
        remove_thumbnails(db, &orphans).await;
        if row_missing && src_stat.is_dir() {
            // The rename itself succeeded; a failing index is only logged
            // (the next scan retries it).
            if let Err(e) = self.scan(db, to).await {
                tracing::warn!(path = %to, error = %e, "Indexing a moved untracked tree failed");
            }
        }
        if row_missing || queued {
            queue::wake();
        }
        Ok(())
    }

    /// A hashed file row `row` moved to `to` with its bytes unchanged
    /// (readable at `read_at`): its type is kept when the extension is (the
    /// only part of the name [`super::detect`] reads), otherwise re-detected
    /// from the leading bytes — re-reading them is simpler than storing the
    /// byte family — and stored on the row; `thumbnails` follow the type.
    /// `stale`: the hashes the caller's transaction drops, locked with the
    /// row's in one order. `true` when `thumbnails` were queued.
    pub(super) async fn retype_moved<C: sea_orm::ConnectionTrait>(
        &self,
        db: &C,
        row: &entry::Model,
        stale: &[Vec<u8>],
        to: &str,
        read_at: &str,
    ) -> Result<bool, WriteError> {
        let Some(hash) = row.hash.as_deref().filter(|_| row.is_file()) else {
            return Ok(false); // a directory, or not hashed yet: its re-hash types it
        };
        let mut hashes: Vec<&[u8]> = stale.iter().map(Vec::as_slice).collect();
        hashes.push(hash);
        queue::lock_hashes(db, &hashes).await?;
        let content_type = match &row.content_type {
            Some(stored) if super::same_extension(&row.path, to) => stored.clone(),
            _ => {
                let size = u64::try_from(row.size).unwrap_or(0);
                let header = match self.is_s3() {
                    // No row lookup inside the caller's transaction.
                    true => self.s3_head(read_at, size, super::SNIFF_LEN).await?,
                    false => self.read_file_prefix(read_at, super::SNIFF_LEN).await?,
                };
                let detected = super::detect(to, &header, size);
                entry::Entity::update_many()
                    .col_expr(entry::Column::ContentType, detected.into())
                    .filter(entry::Column::Id.eq(row.id))
                    .exec(db)
                    .await?;
                detected.to_string()
            }
        };
        let on_existing = queue::OnExisting::RearmFailed;
        Ok(queue::enqueue_thumbnails(db, hash, &content_type, on_existing).await?)
    }

    /// Lock the rows (or, without a row, the paths) `from` and `to` in path
    /// order — two opposite renames must not deadlock — and return the row
    /// at `from`.
    pub(super) async fn lock_pair<C: sea_orm::ConnectionTrait>(
        &self,
        db: &C,
        from: &str,
        to: &str,
    ) -> Result<Option<entry::Model>, WriteError> {
        let id = self.model.id;
        Ok(if from < to {
            let row = lock_path_row(db, id, from).await?;
            lock_path_row(db, id, to).await?;
            row
        } else {
            lock_path_row(db, id, to).await?;
            lock_path_row(db, id, from).await?
        })
    }

    /// Lexical destination path with its parent directory created.
    pub(super) async fn prepare_destination(&self, to: &str) -> Result<PathBuf, WriteError> {
        let dst_full = self.resolve_safe_path_lexical(to).await?;
        if let Some(parent) = parent_of(to) {
            self.check_creatable(parent).await?;
        }
        if let Some(parent) = dst_full.parent() {
            fs::create_dir_all(parent).await?;
        }
        if let Some(parent) = parent_of(to) {
            self.resolve_safe_path(parent).await?;
        }
        Ok(dst_full)
    }

    /// The existing destination's stat (`None` when free); an existing one
    /// is an error unless `overwrite`. The link itself is stat'ed, never its
    /// target: a dangling symlink is an existing destination too.
    pub(super) async fn destination_stat(
        &self,
        to: &str,
        overwrite: bool,
    ) -> Result<Option<super::EntryStat>, WriteError> {
        let dst_full = self.resolve_safe_path_lexical(to).await?;
        let stat = match fs::symlink_metadata(&dst_full).await {
            Ok(meta) => Some(super::entry_stat(&meta)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        match stat {
            Some(_) if !overwrite => Err(WriteError::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "destination exists",
            ))),
            stat => Ok(stat),
        }
    }
}

/// Reject the root, temp names, and a destination inside the source or
/// containing it: replacing an ancestor of the source would delete the
/// source along with it.
/// `CrossesDevices` unless `from`'s and `to`'s directories (both existing)
/// lie on one filesystem. Only a fast path: bind mounts of one device still
/// fail the rename itself with `EXDEV`, mapped the same way.
async fn same_filesystem(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let dev = async |p: &Path| match p.parent() {
        Some(dir) => fs::metadata(dir).await.map(|m| Some(m.dev())),
        None => Ok(None),
    };
    match (dev(from).await?, dev(to).await?) {
        (Some(a), Some(b)) if a != b => Err(io::Error::new(
            io::ErrorKind::CrossesDevices,
            super::CROSSES_DEVICES,
        )),
        _ => Ok(()),
    }
}

pub(super) fn check_pair(from: &str, to: &str) -> Result<(), WriteError> {
    if from.is_empty() || to.is_empty() {
        return Err(invalid("the storage root cannot be moved or replaced"));
    }
    if is_temp_name(from) || is_temp_name(to) {
        return Err(invalid("reserved file name"));
    }
    if to.starts_with(&format!("{from}/")) {
        return Err(invalid("cannot move or copy a directory into itself"));
    }
    if from.starts_with(&format!("{to}/")) {
        return Err(invalid(
            "cannot move or copy onto an ancestor of the source",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_pair_rejects_root_nesting_and_ancestors() {
        assert!(check_pair("", "x").is_err());
        assert!(check_pair("a", "").is_err());
        assert!(check_pair("a", "a/b").is_err());
        assert!(
            check_pair("a/b", "a").is_err(),
            "destination is an ancestor"
        );
        assert!(check_pair("a/b/c", "a").is_err());
        assert!(check_pair("a", "ab").is_ok());
        assert!(check_pair("ab/c", "a").is_ok());
        assert!(check_pair("a", ".byteburrow-upload-1").is_err());
        assert!(check_pair(".byteburrow-upload-1/x", "y").is_err());
    }
}
