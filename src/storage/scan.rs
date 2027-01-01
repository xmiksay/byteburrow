//! `Storage::scan` (split from `reconcile.rs` by the 400-line cap): walk a
//! subtree and reconcile every path in it. With `follow_external_symlinks`
//! (ADR 0023) a symlinked directory leading outside the storage root is
//! descended too — each distinct target once per scan, so a symlink cycle
//! (or a second link to a target already walked) is skipped and logged and
//! the walk always ends.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use super::Storage;
use super::reconcile::Reconciled;
use super::rows::{find_row, norm};
use super::temp::{is_temp_name, sweep_if_stale};
use super::write::WriteError;
use crate::entity::entry::{self, EntryType};

/// Summary of [`Storage::scan`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ScanSummary {
    /// Rows the scan inserted.
    pub created: usize,
    /// Files whose hashing was queued.
    pub queued: usize,
}

impl Storage {
    /// Reconcile `path` and, for a directory, its whole subtree: new paths
    /// get rows, changed files a queued re-hash, vanished children lose
    /// their rows. Ignored and in-flight upload names are skipped. A
    /// symlinked directory is not descended into — unless the storage
    /// follows external symlinks and it leads outside the root (a target
    /// inside the root is scanned at its own path), once per target.
    /// `""` scans the storage.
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
        let follow = match self.follows_external_symlinks() {
            true => Some(self.canonical_root().await?),
            false => None,
        };
        let mut followed = HashSet::new();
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
                    let descend = match (child.entry_type, &follow) {
                        (EntryType::Directory, _) => true,
                        (EntryType::Symlink, Some(base)) => {
                            self.follow_external(base, &child.path, &mut followed).await
                        }
                        _ => false,
                    };
                    stack.push((child.path.clone(), descend));
                }
            }
        }
        Ok(summary)
    }

    /// Whether the scan descends the symlink at `path`: it leads to a
    /// directory outside `base` (the canonical storage root) not walked in
    /// this scan yet. A repeated target — a cycle included — is logged.
    async fn follow_external(
        &self,
        base: &Path,
        path: &str,
        followed: &mut HashSet<PathBuf>,
    ) -> bool {
        let Ok((target, stat)) = self.resolve_entry(path).await else {
            return false; // broken: its reconcile logs it
        };
        if target.starts_with(base) || stat.entry_type != EntryType::Directory {
            return false;
        }
        if !followed.insert(target.clone()) {
            tracing::warn!(
                path,
                target = %target.display(),
                "Scan: symlink target already walked (a cycle or a repeat); not descended"
            );
            return false;
        }
        true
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
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
