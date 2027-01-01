//! Mapping a storage-relative path onto the filesystem: lexical joining and
//! the traversal-safe resolution every request-driven operation uses.

use super::{Storage, is_temp_name};
use std::io;
use std::path::{Path, PathBuf};
use tracing::instrument;

impl Storage {
    /// Get the full filesystem path for a subpath within this storage.
    ///
    /// **Security:** This only performs lexical joining; it does NOT verify the
    /// resolved path stays inside the storage root. Prefer [`Self::resolve_safe_path`]
    /// for any operation driven by user input, which canonicalizes the path and
    /// rejects traversal (`..`) escapes. Use `get_full_path` only when the sub_path
    /// is trusted (e.g. constructed internally) or for paths that may not yet exist
    /// (canonicalize requires the file to be present).
    #[instrument]
    pub fn get_full_path(&self, sub_path: &str) -> PathBuf {
        self.join_sub_path(Path::new(&self.model.path), sub_path)
    }

    /// Resolve a user-supplied sub-path to an absolute filesystem path,
    /// verifying it stays inside this storage's root directory — unless the
    /// storage follows external symlinks (ADR 0023), when a symlink may lead
    /// anywhere the server can reach.
    ///
    /// This defends against path-traversal attacks (e.g. `../../etc/passwd`) by
    /// canonicalizing the resulting path and checking it starts with the
    /// canonicalized storage root. Use this for any read/write/delete operation
    /// driven by request input.
    ///
    /// Returns [`io::ErrorKind::NotFound`] if the path does not exist yet
    /// (canonicalize requires existence); for not-yet-created paths use
    /// [`Self::resolve_safe_path_lexical`].
    ///
    /// An in-progress upload temp path ([`is_temp_name`]: write temps,
    /// chunked-upload directories of other users) is `NotFound` too: this is
    /// the choke point of every read (stat, ranged read, listing, copy
    /// source), so no door serves one.
    #[instrument]
    pub async fn resolve_safe_path(&self, sub_path: &str) -> io::Result<PathBuf> {
        self.local_only()?;
        refuse_temp(sub_path)?;
        let root = self.canonical_root().await?;
        self.resolve_in(&root, sub_path).await
    }

    /// The canonical storage root, an error naming it when inaccessible.
    pub(super) async fn canonical_root(&self) -> io::Result<PathBuf> {
        tokio::fs::canonicalize(&self.model.path)
            .await
            .map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("storage root '{}' inaccessible: {}", self.model.path, e),
                )
            })
    }

    /// Whether a symlink may lead outside the storage root (ADR 0023): the
    /// storage's admin-set `follow_external_symlinks`, never for S3.
    pub fn follows_external_symlinks(&self) -> bool {
        !self.is_s3() && self.model.follow_external_symlinks
    }

    /// [`Self::resolve_safe_path`] against `root`, the storage root already
    /// canonicalized ([`Self::canonical_root`]), so a caller probing many
    /// paths canonicalizes it once. With [`Self::follows_external_symlinks`]
    /// a path resolving outside `root` is allowed (ADR 0023).
    pub(super) async fn resolve_in(&self, root: &Path, sub_path: &str) -> io::Result<PathBuf> {
        refuse_temp(sub_path)?;
        let candidate = self.join_sub_path(root, sub_path);
        let canonical = tokio::fs::canonicalize(&candidate).await.map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("path '{}' inaccessible: {}", candidate.display(), e),
            )
        })?;

        if !canonical.starts_with(root) && !self.follows_external_symlinks() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, EscapesRoot));
        }
        Ok(canonical)
    }

    /// Containment of a path about to be created (with any missing
    /// ancestors): its deepest existing ancestor, or the path itself, must
    /// resolve inside the root — checked *before* anything is created, so a
    /// symlinked ancestor leading out of the storage gets nothing made
    /// behind it. Unless the storage follows external symlinks (ADR 0023).
    pub(super) async fn check_creatable(&self, sub_path: &str) -> io::Result<()> {
        let mut probe = sub_path.trim_matches('/');
        loop {
            match self.resolve_safe_path(probe).await {
                Ok(_) => return Ok(()),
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

    /// Whether `sub_path` — or, while it does not exist, its deepest
    /// existing ancestor — resolves outside the canonical storage root: it
    /// is, or lies behind, a followed external symlink (ADR 0023). Never
    /// for S3.
    pub async fn resolves_outside_root(&self, sub_path: &str) -> io::Result<bool> {
        if self.is_s3() {
            return Ok(false);
        }
        let root = self.canonical_root().await?;
        let mut probe = sub_path.trim_matches('/');
        loop {
            match tokio::fs::canonicalize(self.join_sub_path(&root, probe)).await {
                Ok(canonical) => return Ok(!canonical.starts_with(&root)),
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

    /// Why `sub_path` cannot be watched by inotify (`notify`): an S3
    /// storage, or a path [`Self::resolves_outside_root`] (ADR 0023).
    pub async fn watch_refusal(&self, sub_path: &str) -> io::Result<Option<&'static str>> {
        if self.is_s3() {
            return Ok(Some(super::S3_NO_WATCH));
        }
        Ok(self
            .resolves_outside_root(sub_path)
            .await?
            .then_some(super::NO_WATCH_OUTSIDE_ROOT))
    }

    /// Lexically resolve a user-supplied sub-path against the storage root,
    /// rejecting any `..` component that would escape the root.
    ///
    /// Use this for paths that do not yet exist on disk (create/rename) where
    /// `canonicalize` would fail. The parent directory, if it exists, is
    /// canonicalized to confirm containment.
    #[instrument]
    pub async fn resolve_safe_path_lexical(&self, sub_path: &str) -> io::Result<PathBuf> {
        self.local_only()?;
        let root = self.canonical_root().await?;

        let candidate = self.join_sub_path(&root, sub_path);

        // Walk components manually to reject traversal without requiring existence.
        let mut depth: i32 = 0;
        for comp in candidate
            .strip_prefix(&root)
            .unwrap_or(candidate.as_path())
            .components()
        {
            match comp {
                std::path::Component::ParentDir => {
                    depth -= 1;
                    if depth < 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "path escapes storage root",
                        ));
                    }
                }
                std::path::Component::Normal(_) => depth += 1,
                std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "absolute path not allowed within storage",
                    ));
                }
                std::path::Component::CurDir => {}
            }
        }

        Ok(candidate)
    }

    /// An S3 storage has no local paths: every filesystem helper refuses it,
    /// so a code path that missed the S3 dispatch fails instead of touching
    /// the server's disk.
    pub(super) fn local_only(&self) -> io::Result<()> {
        match self.is_s3() {
            true => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "an S3 storage has no local paths",
            )),
            false => Ok(()),
        }
    }

    /// [`Self::local_only`] for the write path: `msg` (400) for S3.
    pub(super) fn refuse_s3(&self, msg: &str) -> Result<(), super::WriteError> {
        match self.is_s3() {
            true => Err(super::write::invalid(msg)),
            false => Ok(()),
        }
    }

    /// Join a sub-path onto a given base, stripping a leading slash.
    pub(super) fn join_sub_path(&self, base: &Path, sub_path: &str) -> PathBuf {
        let sanitized = sub_path.trim_start_matches('/');
        let mut full = base.to_path_buf();
        if !sanitized.is_empty() {
            full.push(sanitized);
        }
        full
    }
}

/// The error of a path resolving outside the storage root while the storage
/// does not follow external symlinks: `PermissionDenied` to every door, and
/// to reconciliation ([`escapes_root`]) a path whose rows must go — content
/// indexed while the flag was on (ADR 0023).
#[derive(Debug)]
struct EscapesRoot;

impl std::fmt::Display for EscapesRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("resolved path escapes storage root")
    }
}

impl std::error::Error for EscapesRoot {}

/// Whether `e` is [`Storage::resolve_safe_path`] refusing a path that
/// resolves outside the storage root.
pub(crate) fn escapes_root(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<EscapesRoot>())
}

/// An in-progress upload temp path resolves `NotFound` ([`is_temp_name`]).
fn refuse_temp(sub_path: &str) -> io::Result<()> {
    if is_temp_name(sub_path) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "in-progress upload temp path",
        ));
    }
    Ok(())
}
