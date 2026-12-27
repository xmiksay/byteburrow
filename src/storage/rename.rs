//! `Storage::rename` — part of the single write path (`write.rs`).

use std::io;
use std::path::PathBuf;

use sea_orm::{DatabaseConnection, TransactionTrait};
use tokio::fs;

use super::Storage;
use super::gc::{gc_hashes, remove_thumbnails};
use super::rows::{norm, parent_of, row_for_update};
use super::temp::is_temp_name;
use super::write::{WriteError, invalid, remove_fs};
use crate::job::queue;

impl Storage {
    /// Rename/move `from` to `to`. An existing destination is replaced only
    /// with `overwrite` (WebDAV `Overwrite: T`); otherwise it is an
    /// [`io::ErrorKind::AlreadyExists`] error (409). The rows keep their ids,
    /// so shares, owners and flags survive; a directory's subtree is
    /// rewritten in one statement.
    pub async fn rename(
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
        let (_, src_stat) = self.resolve_entry(from).await?;
        let src_full = self.resolve_safe_path_lexical(from).await?;
        let dst_full = self.prepare_destination(to).await?;
        let dst_stat = self.destination_stat(to, overwrite).await?;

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

    /// The existing destination's stat (`None` when free); an existing one
    /// is an error unless `overwrite`.
    pub(super) async fn destination_stat(
        &self,
        to: &str,
        overwrite: bool,
    ) -> Result<Option<super::EntryStat>, WriteError> {
        match self.stat_entry(to).await.ok() {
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
