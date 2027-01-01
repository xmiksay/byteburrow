//! Share roots resolved for containment checks (ADR 0005): does a storage
//! path resolve, following symlinks, inside a share root? A caller checking
//! many paths resolves the root once ([`Storage::share_bound`]) and probes
//! each path against it ([`Storage::resolves_under`]). An S3 storage (no
//! symlinks) and a storage following external symlinks (ADR 0023: content
//! behind a symlink is an ordinary part of the storage) compare storage
//! paths instead — the share root must still exist.
//!
//! EACCES has one policy here: a root, or a path below it, the server may
//! not resolve is unreachable (hidden), never an error. A root that is gone
//! or resolves outside the storage reaches nothing too; other I/O errors
//! (EIO, ESTALE, ELOOP, …) are returned for the caller to judge.

use super::Storage;
use super::s3::lexical;
use std::io;
use std::path::{Path, PathBuf};

/// A share root resolved once: the canonical storage root and the canonical
/// share root (for S3, the root's lexical key path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareBound {
    base: PathBuf,
    root: PathBuf,
    /// The share root's lexical storage path when paths are compared as
    /// storage paths, not resolved (S3, or following external symlinks).
    by_path: Option<PathBuf>,
}

impl ShareBound {
    /// The resolved share root.
    pub fn path(&self) -> &Path {
        &self.root
    }
}

/// A resolution error that means "reaches nothing", not a failure: the path
/// is gone, or the server may not resolve it (EACCES) or it escapes the
/// storage (both `PermissionDenied`, [`Storage::resolve_safe_path`]).
fn unreachable(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::PermissionDenied
    )
}

impl Storage {
    /// Whether storage path `path` resolves, following symlinks, inside
    /// storage path `root`. A path not created yet is judged by its deepest
    /// existing ancestor. Confines a share token to its subtree even when a
    /// symlink inside the share points elsewhere in the storage — except in
    /// a storage following external symlinks, where the storage path alone
    /// decides (ADR 0023). A root that
    /// does not exist is `NotFound`; one the server may not resolve, or that
    /// leaves the storage, reaches nothing (`false`).
    pub async fn resolves_within(&self, root: &str, path: &str) -> io::Result<bool> {
        if self.is_s3() {
            return Ok(lexical(path).starts_with(lexical(root)));
        }
        // Not `share_bound`: it folds a missing root into `None`, and here a
        // missing root must stay a `NotFound` error (the caller answers 404).
        match self.resolve_bound(root).await {
            Ok(bound) => self.resolves_under(&bound, path).await,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Share root `root` resolved for [`Self::resolves_under`]: `None` when
    /// it reaches nothing — it (or the storage root) does not exist, the
    /// server may not resolve it (EACCES) or it resolves outside the
    /// storage. Other I/O errors are returned.
    pub async fn share_bound(&self, root: &str) -> io::Result<Option<ShareBound>> {
        match self.resolve_bound(root).await {
            Ok(bound) => Ok(Some(bound)),
            Err(e) if unreachable(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn resolve_bound(&self, root: &str) -> io::Result<ShareBound> {
        if self.is_s3() {
            return match self.s3_share_bound(root).await? {
                Some(root) => Ok(ShareBound {
                    base: PathBuf::new(),
                    by_path: Some(root.clone()),
                    root,
                }),
                None => Err(io::ErrorKind::NotFound.into()),
            };
        }
        let base = self.canonical_root().await?;
        let by_path = self.follows_external_symlinks().then(|| lexical(root));
        let root = self.resolve_in(&base, root).await?;
        Ok(ShareBound {
            base,
            root,
            by_path,
        })
    }

    /// [`Self::resolves_within`] against an already resolved root (`bound`,
    /// from [`Self::share_bound`]). A path (or its deepest existing
    /// ancestor) the server may not resolve is outside (`false`).
    pub async fn resolves_under(&self, bound: &ShareBound, path: &str) -> io::Result<bool> {
        if let Some(share) = &bound.by_path {
            return Ok(lexical(path).starts_with(share));
        }
        let mut probe = path.trim_matches('/');
        loop {
            match self.resolve_in(&bound.base, probe).await {
                Ok(full) => return Ok(full.starts_with(&bound.root)),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Ok(false),
                Err(e)
                    if !probe.is_empty()
                        && matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                {
                    probe = probe.rsplit_once('/').map_or("", |(parent, _)| parent);
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
#[path = "bound_tests.rs"]
mod tests;
