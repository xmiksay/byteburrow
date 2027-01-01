//! `Storage::scan` (split from `reconcile.rs` by the 400-line cap): walk a
//! subtree and reconcile every path in it. With `follow_external_symlinks`
//! (ADR 0023) a symlinked directory leading outside the storage root is
//! descended too — every link to it, but never one whose target is already
//! on its own descent chain (a cycle: skipped and logged), and at most
//! [`MAX_FOLLOWED`] links per scan, so the walk always ends. Without the
//! flag, rows below a path that now resolves outside the root (indexed
//! while it was on) are dropped.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect};

use super::Storage;
use super::reconcile::Reconciled;
use super::resolve::escapes_root;
use super::rows::{find_row, norm};
use super::temp::{is_temp_name, sweep_if_stale};
use super::write::WriteError;
use crate::entity::entry::{self, EntryType};

/// External symlinks one scan descends at most: links to the same targets
/// nested in each other multiply the walk without forming a cycle.
pub(super) const MAX_FOLLOWED: usize = 1024;

/// Paths [`Storage::forget_escaping`] reads per query.
const FORGET_PAGE: u64 = 500;

/// The canonical targets of the external symlinks a path was reached
/// through, outermost first.
type Chain = Arc<Vec<PathBuf>>;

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
    /// inside the root is scanned at its own path) without closing a cycle.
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
        let mut budget = MAX_FOLLOWED;
        // `None`: reconcile the path, do not descend.
        let mut stack: Vec<(String, Option<Chain>)> = vec![(root, Some(Chain::default()))];
        while let Some((rel, chain)) = stack.pop() {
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
                    Err(WriteError::Io(e)) if escapes_root(&e) => {
                        // Its rows were dropped (`reconcile_path`).
                        tracing::debug!(path = %rel, "Scan: outside the storage root; not followed");
                        continue;
                    }
                    Err(WriteError::Io(e)) => {
                        tracing::warn!(path = %rel, error = %e, "Scan: skipping unreadable entry");
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            let Some(chain) = chain else {
                continue;
            };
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
                        (EntryType::Directory, _) => Some(chain.clone()),
                        (EntryType::Symlink, Some(base)) => self
                            .follow_external(base, &child.path, &chain, &mut budget)
                            .await
                            .map(|target| {
                                let mut next = chain.as_ref().clone();
                                next.push(target);
                                Arc::new(next)
                            }),
                        _ => None,
                    };
                    stack.push((child.path.clone(), descend));
                }
            }
        }
        Ok(summary)
    }

    /// The canonical target of the symlink at `path` when the scan descends
    /// it: a directory outside `base` (the canonical storage root) that is
    /// not an ancestor of, or the same as, the link's own directory or a
    /// target on `chain` — else following it would close a cycle, which is
    /// logged. Each descent takes one of `budget`; none is left, the link is
    /// logged and skipped.
    pub(super) async fn follow_external(
        &self,
        base: &Path,
        path: &str,
        chain: &[PathBuf],
        budget: &mut usize,
    ) -> Option<PathBuf> {
        let Ok((target, stat)) = self.resolve_entry(path).await else {
            return None; // broken: its reconcile logs it
        };
        if target.starts_with(base) || stat.entry_type != EntryType::Directory {
            return None;
        }
        let parent = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        let here = self.resolve_safe_path(parent).await.ok();
        let cycle = chain
            .iter()
            .chain(here.as_ref())
            .any(|p| p.starts_with(&target));
        if cycle {
            tracing::warn!(
                path,
                target = %target.display(),
                "Scan: symlink cycle; not descended"
            );
            return None;
        }
        if *budget == 0 {
            tracing::warn!(
                path,
                target = %target.display(),
                "Scan: {MAX_FOLLOWED} external symlinks followed already; not descended"
            );
            return None;
        }
        *budget -= 1;
        Some(target)
    }

    /// Drop the rows below every symlink that now resolves outside the
    /// root, with their content (hashes, photo, face and thumbnail data
    /// GC'd) — run when `follow_external_symlinks` is switched off (ADR
    /// 0023), so nothing indexed while it was on stays reachable through
    /// the photo, face or DLNA libraries. Returns the paths dropped. A
    /// no-op while the storage follows external symlinks, and for S3.
    pub async fn forget_escaping(
        &self,
        db: &DatabaseConnection,
    ) -> Result<Vec<String>, WriteError> {
        self.forget_escaping_paged(db, FORGET_PAGE).await
    }

    /// [`Self::forget_escaping`], reading the storage's paths `page` at a
    /// time in path order (keyset on `path`), so a large storage is never
    /// loaded into memory at once.
    pub(super) async fn forget_escaping_paged(
        &self,
        db: &DatabaseConnection,
        page: u64,
    ) -> Result<Vec<String>, WriteError> {
        if self.is_s3() || self.follows_external_symlinks() {
            return Ok(Vec::new());
        }
        let mut dropped: Vec<String> = Vec::new();
        let mut after = String::new();
        loop {
            let paths: Vec<String> = entry::Entity::find()
                .select_only()
                .column(entry::Column::Path)
                .filter(entry::Column::StorageId.eq(self.model.id))
                .filter(entry::Column::Path.gt(after.as_str()))
                .order_by_asc(entry::Column::Path)
                .limit(page)
                .into_tuple()
                .all(db)
                .await?;
            let Some(last) = paths.last() else {
                return Ok(dropped);
            };
            after = last.clone();
            for path in paths {
                // Ancestors sort first, so a row below a dropped link (on
                // this page or a later one; gone with it) is skipped.
                let below_dropped = dropped.iter().any(|d| {
                    path.strip_prefix(d.as_str())
                        .is_some_and(|r| r.starts_with('/'))
                });
                if below_dropped {
                    continue;
                }
                // Only a symlink (the last component; ancestors were visited
                // first) can lead out; other rows cost an `lstat`.
                let is_link = tokio::fs::symlink_metadata(self.get_full_path(&path))
                    .await
                    .is_ok_and(|m| m.file_type().is_symlink());
                if !is_link {
                    continue;
                }
                match self.resolve_safe_path(&path).await {
                    Err(e) if escapes_root(&e) => {
                        self.forget(db, &path).await?;
                        tracing::info!(path, "Outside the storage root: rows dropped");
                        dropped.push(path);
                    }
                    _ => {}
                }
            }
        }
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
