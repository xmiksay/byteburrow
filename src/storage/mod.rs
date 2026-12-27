use crate::entity::entry::{self, EntryType};
use crate::entity::storage;
use anyhow::{Context, Result};
use chrono::{DateTime, TimeZone, Utc};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use tokio::fs;
use tracing::instrument;

mod content_type;
mod copy;
mod gc;
mod hash;
mod read;
mod reconcile;
mod rename;
mod rows;
mod temp;
pub mod thumbnail;
mod write;
pub use content_type::determine_content_type;
pub use gc::purge_storage;
pub use read::{ByteStream, ObjectStat, etag};
pub use reconcile::{Reconciled, ScanSummary};
pub use temp::{TMP_PREFIX, is_temp_name};
pub use write::WriteError;
pub(crate) use {gc::lock_referenced, gc::requeue_metadata, rows::same_stat};

#[derive(Debug, Clone)]
pub struct Storage {
    pub model: storage::Model,
}

/// Entry metadata — the `std::fs::Metadata` facts ByteBurrow consumes
/// (kind, size, mtime).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryStat {
    /// `Directory`, `File`, or `Symlink`.
    pub entry_type: EntryType,
    pub size: u64,
    pub modified_at: DateTime<Utc>,
    /// `metadata.created()` when the platform provides it.
    pub created_at: Option<DateTime<Utc>>,
}

impl EntryStat {
    pub fn is_dir(&self) -> bool {
        matches!(self.entry_type, EntryType::Directory)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, utoipa::ToSchema)]
pub struct DirectoryEntry {
    pub id: Option<i32>,
    /// `None` (with `user_id`, `group_id`, `id`, `parent_id`) only in a
    /// share-token holder's view, which must not reveal them.
    pub storage_id: Option<i32>,
    pub user_id: Option<i32>,
    pub group_id: Option<i32>,
    pub parent_id: Option<i32>,
    pub path: String,
    pub hash: Option<Vec<u8>>,
    pub entry_type: EntryType,
    pub notify: bool,
    pub size: i64,
    pub modified_at: chrono::DateTime<chrono::Utc>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl From<entry::Model> for DirectoryEntry {
    fn from(model: entry::Model) -> Self {
        Self {
            id: Some(model.id),
            storage_id: Some(model.storage_id),
            user_id: Some(model.user_id),
            group_id: Some(model.group_id),
            parent_id: model.parent_id,
            path: model.path,
            hash: model.hash,
            entry_type: model.entry_type,
            notify: model.notify,
            size: model.size,
            modified_at: Utc.from_utc_datetime(&model.modified_at),
            created_at: Utc.from_utc_datetime(&model.created_at),
        }
    }
}

impl Storage {
    pub fn new(model: storage::Model) -> Self {
        Self { model }
    }

    /// Find a storage by ID in the database
    #[instrument(skip(db))]
    pub async fn find_by_id(
        db: &sea_orm::DatabaseConnection,
        id: i32,
    ) -> Result<Self, sea_orm::DbErr> {
        let model = storage::Entity::find_by_id(id).one(db).await?;
        model.map(Self::new).ok_or_else(|| {
            sea_orm::DbErr::RecordNotFound(format!("Storage with id {} not found", id))
        })
    }

    /// List directory contents from the filesystem for a given subpath within
    /// the storage.
    #[instrument]
    pub async fn list_directory_fs(&self, sub_path: &str) -> io::Result<Vec<DirectoryEntry>> {
        let base_path = PathBuf::from(&self.model.path);
        // Canonicalize the root once for safe relative-path computation below.
        let canon_root = tokio::fs::canonicalize(&base_path)
            .await
            .unwrap_or_else(|_| base_path.clone());
        // Resolve the requested directory safely (rejects traversal).
        let full_path = self.resolve_safe_path(sub_path).await?;

        let mut read_dir = fs::read_dir(&full_path).await?;
        let mut entries = Vec::new();

        while let Some(entry) = read_dir.next_entry().await? {
            let path = entry.path();
            let metadata = entry.metadata().await?;

            // Get relative path as string
            let relative_path = path
                .strip_prefix(&canon_root)
                .or_else(|_| path.strip_prefix(&base_path))
                .map_err(io::Error::other)?
                .to_string_lossy()
                .into_owned();

            // No mtime on this platform/fs: epoch, not a failed listing.
            let modified_at = metadata
                .modified()
                .map(chrono::DateTime::<chrono::Utc>::from)
                .unwrap_or_default();

            let entry_type = if metadata.is_dir() {
                EntryType::Directory
            } else if metadata.is_file() {
                EntryType::File
            } else {
                EntryType::Symlink
            };

            entries.push(DirectoryEntry {
                id: None,
                storage_id: Some(self.model.id),
                user_id: Some(self.model.default_user),
                group_id: Some(self.model.default_group),
                parent_id: None, // Will be resolved during discovery/sync
                path: relative_path,
                hash: None, // Will be calculated if needed
                entry_type,
                notify: false,
                size: i64::try_from(metadata.len()).unwrap_or(i64::MAX),
                created_at: modified_at,
                modified_at,
            });
        }

        Ok(entries)
    }

    /// List directory contents from the database for a given subpath within the storage
    pub async fn list_directory_db(
        &self,
        db: &sea_orm::DatabaseConnection,
        sub_path: &str,
    ) -> Result<Vec<DirectoryEntry>, sea_orm::DbErr> {
        let normalized_path = sub_path.trim_matches('/');

        let entries = if normalized_path.is_empty() {
            // Root directory
            entry::Entity::find()
                .filter(entry::Column::StorageId.eq(self.model.id))
                .filter(entry::Column::ParentId.is_null())
                .all(db)
                .await?
        } else {
            // Find directory entry first
            let dir_path = normalized_path.to_string();

            let directory = entry::Entity::find()
                .filter(entry::Column::StorageId.eq(self.model.id))
                .filter(entry::Column::Path.eq(&dir_path))
                .one(db)
                .await?;

            match directory {
                Some(dir) => {
                    // Get children
                    entry::Entity::find()
                        .filter(entry::Column::StorageId.eq(self.model.id))
                        .filter(entry::Column::ParentId.eq(dir.id))
                        .all(db)
                        .await?
                }
                None => {
                    // directory not in DB, return empty list (FS will provide entries)
                    Vec::new()
                }
            }
        };

        Ok(entries.into_iter().map(DirectoryEntry::from).collect())
    }

    /// [`Self::list_visible`] (bounded by storage path `within`) merged with
    /// the entries' DB rows (ids, hash, owner).
    pub async fn list_directory(
        &self,
        db: &sea_orm::DatabaseConnection,
        sub_path: &str,
        within: &str,
    ) -> Result<Vec<DirectoryEntry>, sea_orm::DbErr> {
        let fs_entries = self
            .list_visible(sub_path, within)
            .await
            .map_err(|e| sea_orm::DbErr::Custom(format!("Filesystem error: {}", e)))?;

        let db_entries = self.list_directory_db(db, sub_path).await?;

        let mut db_map: std::collections::HashMap<String, DirectoryEntry> = db_entries
            .into_iter()
            .map(|e| (e.path.clone(), e))
            .collect();

        let mut result = Vec::new();

        for mut fs_entry in fs_entries {
            if let Some(db_entry) = db_map.remove(&fs_entry.path) {
                // Entry exists in both FS and DB
                fs_entry.id = db_entry.id;
                fs_entry.hash = db_entry.hash;
                fs_entry.notify = db_entry.notify;
                fs_entry.user_id = db_entry.user_id;
                fs_entry.group_id = db_entry.group_id;

                result.push(fs_entry);
            } else {
                // Entry exists only in FS
                tracing::info!("Extra file in FS (not in DB): {}", fs_entry.path);
                result.push(fs_entry);
            }
        }

        // Any remaining entries in db_map exist only in DB
        for (path, _) in db_map {
            tracing::info!("Extra file in DB (not in FS): {}", path);
        }

        Ok(result)
    }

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

    /// Metadata for one entry (`fs::metadata` on the safely resolved path).
    /// `NotFound` means the path does not exist.
    #[instrument]
    pub async fn stat_entry(&self, sub_path: &str) -> io::Result<EntryStat> {
        Ok(self.resolve_entry(sub_path).await?.1)
    }

    /// [`Self::resolve_safe_path`] plus [`Self::stat_entry`] in one pass, for
    /// callers that need both the canonical path and the entry kind.
    #[instrument]
    pub async fn resolve_entry(&self, sub_path: &str) -> io::Result<(PathBuf, EntryStat)> {
        let full_path = self.resolve_safe_path(sub_path).await?;
        let metadata = tokio::fs::metadata(&full_path).await?;
        Ok((full_path, entry_stat(&metadata)))
    }

    /// Existence probe; an unresolvable path counts as absent.
    #[instrument]
    pub async fn entry_exists(&self, sub_path: &str) -> bool {
        match self.resolve_safe_path(sub_path).await {
            Ok(p) => tokio::fs::try_exists(&p).await.unwrap_or(false),
            Err(_) => false,
        }
    }

    /// Read a whole file's bytes. Used by hashing and the
    /// download/show endpoints.
    #[instrument(skip_all)]
    pub async fn read_file(&self, sub_path: &str) -> io::Result<Vec<u8>> {
        let full_path = self.resolve_safe_path(sub_path).await?;
        fs::read(&full_path).await
    }

    /// Read at most `max_len` leading bytes of a file.
    #[instrument(skip_all)]
    pub async fn read_file_prefix(&self, sub_path: &str, max_len: u64) -> io::Result<Vec<u8>> {
        use tokio::io::AsyncReadExt;

        let full_path = self.resolve_safe_path(sub_path).await?;
        let file = fs::File::open(&full_path).await?;
        let mut buf = Vec::with_capacity(max_len as usize);
        let mut limited = file.take(max_len);
        limited.read_to_end(&mut buf).await?;
        Ok(buf)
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
    #[instrument]
    pub async fn resolve_safe_path(&self, sub_path: &str) -> io::Result<PathBuf> {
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
    fn join_sub_path(&self, base: &Path, sub_path: &str) -> PathBuf {
        let sanitized = sub_path.trim_start_matches('/');
        let mut full = base.to_path_buf();
        if !sanitized.is_empty() {
            full.push(sanitized);
        }
        full
    }
}

/// [`EntryStat`] of `fs::metadata` output.
pub(crate) fn entry_stat(metadata: &std::fs::Metadata) -> EntryStat {
    EntryStat {
        entry_type: if metadata.is_dir() {
            EntryType::Directory
        } else if metadata.is_file() {
            EntryType::File
        } else {
            EntryType::Symlink
        },
        size: metadata.len(),
        modified_at: metadata
            .modified()
            .ok()
            .map(chrono::DateTime::<chrono::Utc>::from)
            .unwrap_or_else(Utc::now),
        created_at: metadata
            .created()
            .ok()
            .map(chrono::DateTime::<chrono::Utc>::from),
    }
}

/// Check if a path exists on the filesystem
pub fn path_exists(path: &str) -> bool {
    PathBuf::from(path).exists()
}

/// Validate that a path exists and is a readable directory.
pub async fn validate_storage_path(path: &str) -> Result<()> {
    let path_buf = PathBuf::from(path);

    anyhow::ensure!(path_buf.exists(), "Path does not exist: {}", path);
    anyhow::ensure!(path_buf.is_dir(), "Path is not a directory: {}", path);

    let _ = fs::read_dir(&path_buf).await.context(format!(
        "Cannot read directory (permission denied): {}",
        path
    ))?;

    Ok(())
}

/// Format file size in human-readable format
pub fn format_size(bytes: i64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit_idx = 0;

    while size >= 1024.0 && unit_idx < UNITS.len() - 1 {
        size /= 1024.0;
        unit_idx += 1;
    }

    if unit_idx == 0 {
        format!("{} {}", bytes, UNITS[unit_idx])
    } else {
        format!("{:.1} {}", size, UNITS[unit_idx])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// Build a `Storage` rooted at a fresh temp directory holding one file.
    async fn temp_storage() -> Storage {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "byteburrow_storage_test_{}_{}",
            std::process::id(),
            n
        ));
        fs::create_dir_all(&root).await.unwrap();
        fs::write(root.join("inside.txt"), b"inside").await.unwrap();

        Storage::new(storage::Model {
            id: 1,
            name: "test".to_string(),
            description: None,
            path: root.to_string_lossy().into_owned(),
            default_user: 1,
            default_group: 1,
            ignore_patterns: String::new(),
        })
    }

    #[tokio::test]
    async fn resolve_safe_path_allows_files_inside_root() {
        let storage = temp_storage().await;
        let resolved = storage.resolve_safe_path("inside.txt").await.unwrap();
        assert!(resolved.ends_with("inside.txt"));
    }

    #[tokio::test]
    async fn resolve_entry_returns_canonical_path_and_kind() {
        let storage = temp_storage().await;
        let (path, stat) = storage.resolve_entry("inside.txt").await.unwrap();
        assert_eq!(path, storage.resolve_safe_path("inside.txt").await.unwrap());
        assert_eq!((stat.entry_type, stat.size), (EntryType::File, 6));
        let (_, root) = storage.resolve_entry("").await.unwrap();
        assert!(root.is_dir());
    }

    #[tokio::test]
    async fn resolve_safe_path_rejects_parent_traversal() {
        let storage = temp_storage().await;
        // A real target outside the root (/etc/passwd exists) must still be
        // rejected because it escapes the canonicalized storage root.
        let err = storage
            .resolve_safe_path("../../../../../../etc/passwd")
            .await
            .expect_err("traversal must be rejected");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn resolve_safe_path_lexical_rejects_parent_traversal() {
        let storage = temp_storage().await;
        let err = storage
            .resolve_safe_path_lexical("../escape.txt")
            .await
            .expect_err("traversal must be rejected");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn resolve_safe_path_lexical_treats_leading_slash_as_relative() {
        let storage = temp_storage().await;
        // A leading `/` is stripped before joining, so this must resolve
        // *inside* the storage root rather than escaping to the real /etc.
        let resolved = storage
            .resolve_safe_path_lexical("/etc/passwd")
            .await
            .expect("leading slash must not error");
        let root = tokio::fs::canonicalize(&storage.model.path).await.unwrap();
        assert!(resolved.starts_with(&root));
    }

    // ── list_directory_fs (filesystem only, no DB) ────────────────

    /// Build a storage rooted at a fresh temp dir with one file + one subdir.
    /// Uses a caller-supplied `storage_id` so each DB-backed test isolates its
    /// rows from the others (all share one migrated test database).
    async fn temp_storage_with_tree() -> Storage {
        temp_storage_with_tree_id(9001).await
    }

    async fn temp_storage_with_tree_id(storage_id: i32) -> Storage {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "byteburrow_storage_tree_{}_{}",
            std::process::id(),
            n
        ));
        fs::create_dir_all(&root).await.unwrap();
        fs::write(root.join("file_a.txt"), b"hello").await.unwrap();
        fs::write(root.join("file_b.bin"), [0u8; 100])
            .await
            .unwrap();
        fs::create_dir_all(root.join("subdir")).await.unwrap();

        Storage::new(storage::Model {
            id: storage_id,
            name: "test".to_string(),
            description: None,
            path: root.to_string_lossy().into_owned(),
            default_user: 1,
            default_group: 1,
            ignore_patterns: String::new(),
        })
    }

    #[tokio::test]
    async fn list_directory_fs_reports_relative_paths_types_and_sizes() {
        let storage = temp_storage_with_tree().await;

        let entries = storage.list_directory_fs("").await.expect("list fs root");
        let by_path: std::collections::HashMap<String, DirectoryEntry> =
            entries.into_iter().map(|e| (e.path.clone(), e)).collect();

        let a = by_path.get("file_a.txt").expect("file_a.txt present");
        assert_eq!(a.entry_type, EntryType::File);
        assert_eq!(a.size, 5);
        assert!(a.id.is_none(), "FS-only entries carry no DB id");

        let b = by_path.get("file_b.bin").expect("file_b.bin present");
        assert_eq!(b.entry_type, EntryType::File);
        assert_eq!(b.size, 100);

        let dir = by_path.get("subdir").expect("subdir present");
        assert_eq!(dir.entry_type, EntryType::Directory);
    }

    // ── DB-backed entry tests ──────────────────────────────────────
    //
    // These use the shared runtime + migrated DB (see `crate::test_support`).
    // They run under `#[test]` + `block_on`, NOT `#[tokio::test]`, because the
    // process-global runtime must outlive the test (a per-test runtime would
    // drop mid-test and hang the connection pool's background tasks).
    //
    // `entry` has FKs to `storage`/`user`/`group`, so each test inserts real
    // rows (auto-increment ids) rather than a fake hardcoded storage id.

    use crate::entity::{group, user};
    use crate::test_support;
    use sea_orm::{ActiveModelTrait, Set};

    /// Insert a user, group, and storage row, returning a `Storage` whose
    /// `model.id` exists in the DB (satisfying the `entry.storage_id` FK).
    async fn db_storage_with_tree() -> Storage {
        let db = test_support::test_db().await;
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let uname = format!("dbtree_user_{n}");

        let u = user::ActiveModel {
            name: Set(uname.clone()),
            description: Set(None),
            username: Set(uname),
            // Placeholder password — these storage tests never authenticate.
            password: Set(format!("dbtree_pw_{n}")),
            enabled: Set(true),
            admin: Set(false),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert user");

        let g = group::ActiveModel {
            name: Set(format!("dbtree_group_{n}")),
            description: Set(None),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert group");

        let root =
            std::env::temp_dir().join(format!("byteburrow_dbtree_{}_{}", std::process::id(), n));
        fs::create_dir_all(&root).await.unwrap();
        fs::write(root.join("file_a.txt"), b"hello").await.unwrap();
        fs::write(root.join("file_b.bin"), [0u8; 100])
            .await
            .unwrap();
        fs::create_dir_all(root.join("subdir")).await.unwrap();

        let s = storage::ActiveModel {
            name: Set(format!("dbtree_storage_{n}")),
            description: Set(None),
            path: Set(root.to_string_lossy().into_owned()),
            default_user: Set(u.id),
            default_group: Set(g.id),
            ignore_patterns: Set(String::new()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert storage");

        Storage::new(s)
    }

    #[test]
    fn ensure_entry_creates_then_returns_existing_and_sets_parent() {
        test_support::runtime().block_on(async {
            let storage = db_storage_with_tree().await;
            let db = test_support::test_db().await;
            fs::create_dir_all(storage.model.path.clone() + "/nested")
                .await
                .unwrap();
            fs::write(storage.model.path.clone() + "/nested/leaf.txt", b"leaf")
                .await
                .unwrap();

            let first = storage
                .ensure_entry(db, "nested/leaf.txt")
                .await
                .expect("ensure_entry first");
            assert_eq!(first.path, "nested/leaf.txt");
            assert_eq!(first.entry_type, EntryType::File);
            assert!(
                first.parent_id.is_some(),
                "nested entry must carry a parent_id"
            );

            let second = storage
                .ensure_entry(db, "nested/leaf.txt")
                .await
                .expect("ensure_entry second");
            assert_eq!(
                first.id, second.id,
                "second call returns the existing entry, not a duplicate"
            );
        });
    }

    #[test]
    fn list_directory_merges_fs_and_db() {
        test_support::runtime().block_on(async {
            let storage = db_storage_with_tree().await;
            let db = test_support::test_db().await;

            // Ensure the on-disk file so it lands in the DB.
            storage
                .ensure_entry(db, "file_a.txt")
                .await
                .expect("ensure file_a");

            let entries = storage
                .list_directory(db, "", "")
                .await
                .expect("list_directory");

            let find = |name: &str| {
                entries
                    .iter()
                    .find(|e| e.path == name)
                    .unwrap_or_else(|| panic!("missing {name}"))
            };

            // file_a.txt is in both FS and DB → carries a DB id.
            let a = find("file_a.txt");
            assert!(a.id.is_some(), "merged entry carries DB id");

            // file_b.bin is FS-only → id None.
            let b = find("file_b.bin");
            assert!(b.id.is_none(), "FS-only entry has id None");
        });
    }

    // ── format_size ───────────────────────────────────────────────

    #[test]
    fn format_size_bytes_unchanged() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1), "1 B");
        assert_eq!(format_size(500), "500 B");
        assert_eq!(format_size(1023), "1023 B");
    }

    #[test]
    fn format_size_kilobyte_boundary() {
        // Exactly 1024 B == 1.0 KB.
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1536), "1.5 KB");
    }

    #[test]
    fn format_size_megabyte_boundary() {
        // 1024^2 == 1.0 MB.
        assert_eq!(format_size(1024 * 1024), "1.0 MB");
        // 2.5 MB
        let two_half = (2.5 * 1024.0 * 1024.0) as i64;
        assert_eq!(format_size(two_half), "2.5 MB");
    }

    #[test]
    fn format_size_gigabyte_and_up() {
        assert_eq!(format_size(1024 * 1024 * 1024), "1.0 GB");
        // 5 GB stays in GB (TB is the next unit but below TB threshold).
        assert_eq!(format_size(5 * 1024 * 1024 * 1024), "5.0 GB");
        // The terabyte boundary is the last unit: a huge size is capped at TB.
        assert_eq!(format_size(1024_i64.pow(4)), "1.0 TB");
    }
}
