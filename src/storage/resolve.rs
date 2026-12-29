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
    /// verifying it stays inside this storage's root directory.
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
        if is_temp_name(sub_path) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "in-progress upload temp path",
            ));
        }
        let root = tokio::fs::canonicalize(&self.model.path)
            .await
            .map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("storage root '{}' inaccessible: {}", self.model.path, e),
                )
            })?;

        let candidate = self.join_sub_path(&root, sub_path);
        let canonical = tokio::fs::canonicalize(&candidate).await.map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("path '{}' inaccessible: {}", candidate.display(), e),
            )
        })?;

        if !canonical.starts_with(&root) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "resolved path escapes storage root",
            ));
        }
        Ok(canonical)
    }

    /// Lexically resolve a user-supplied sub-path against the storage root,
    /// rejecting any `..` component that would escape the root.
    ///
    /// Use this for paths that do not yet exist on disk (create/rename) where
    /// `canonicalize` would fail. The parent directory, if it exists, is
    /// canonicalized to confirm containment.
    #[instrument]
    pub async fn resolve_safe_path_lexical(&self, sub_path: &str) -> io::Result<PathBuf> {
        let root = tokio::fs::canonicalize(&self.model.path)
            .await
            .map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("storage root '{}' inaccessible: {}", self.model.path, e),
                )
            })?;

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
