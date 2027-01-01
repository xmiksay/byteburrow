use crate::entity::entry::{self, EntryType};
use crate::entity::storage;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sea_orm::EntityTrait;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use tokio::fs;
use tracing::instrument;
use uuid::Uuid;

mod bound;
mod content_type;
mod copy;
mod expected;
mod gc;
mod hash;
mod listing;
mod lock;
mod read;
mod reconcile;
mod rename;
mod resolve;
mod rows;
pub mod s3;
mod scan;
mod temp;
pub mod thumbnail;
mod write;
mod write_error;
pub use bound::ShareBound;
pub use content_type::detect;
pub(crate) use content_type::{SNIFF_LEN, display_type, same_extension};
pub use expected::Expected;
pub use gc::purge_storage;
pub use lock::{StorageMoved, is_storage_moved};
pub use read::{ByteStream, ObjectStat, PathAccess, etag};
pub use reconcile::Reconciled;
pub use scan::ScanSummary;
pub use temp::{TMP_PREFIX, is_temp_name};
pub(crate) use temp::{TempGuard, is_stale};
pub use write::WriteError;
pub(crate) use {gc::lock_referenced, gc::requeue_content, rows::same_stat};

/// Why an S3 storage refuses a scan: nothing outside ByteBurrow writes
/// its bucket (ADR 0021 decision 7).
pub const S3_NO_SCAN: &str =
    "An S3 storage cannot be scanned: ByteBurrow is the only writer of its bucket";
/// … and a watch (inotify) flag.
pub const S3_NO_WATCH: &str = "An S3 storage cannot be watched: there is no inotify for a bucket";
/// A directory behind a symlink leading out of the root is never watched
/// (ADR 0023): changes there are picked up by a scan.
pub const NO_WATCH_OUTSIDE_ROOT: &str = "A directory behind a symlink leading outside the storage root cannot be watched; scan it instead";
/// A rename across filesystems (`EXDEV`: the storage root and a followed
/// symlink's target on different mounts, ADR 0023) — never copied instead.
pub const CROSSES_DEVICES: &str = "Cannot move across filesystems (a symlink leads to another mount): copy, then delete the source";

#[derive(Debug, Clone)]
pub struct Storage {
    pub model: storage::Model,
    /// The S3 backend (ADR 0021); `None` for a local storage.
    s3: Option<s3::Handle>,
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
    pub id: Option<Uuid>,
    /// `None` (with `user_id`, `group_id`, `id`, `parent_id`) only in a
    /// share-token holder's view, which must not reveal them.
    pub storage_id: Option<Uuid>,
    pub user_id: Option<Uuid>,
    pub group_id: Option<Uuid>,
    pub parent_id: Option<Uuid>,
    pub path: String,
    pub hash: Option<Vec<u8>>,
    pub entry_type: EntryType,
    pub notify: bool,
    pub size: i64,
    pub modified_at: chrono::DateTime<chrono::Utc>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// A file's content type as detected when it was written (`detect`:
    /// magic bytes, refined by the extension); while its bytes were never
    /// read, a display-only hint by its name (`display_type`). `null` for
    /// a directory.
    pub content_type: Option<String>,
    /// Stored thumbnails exist for the content (`/thumbnail/{hash}/{size}`,
    /// every size): `true` only in a DB-merged listing.
    pub has_thumbnail: bool,
}

impl From<entry::Model> for DirectoryEntry {
    fn from(model: entry::Model) -> Self {
        let content_type = display_type(model.content_type, &model.path, model.entry_type);
        Self {
            id: Some(model.id),
            storage_id: Some(model.storage_id),
            user_id: Some(model.user_id),
            group_id: Some(model.group_id),
            parent_id: model.parent_id,
            hash: model.hash,
            entry_type: model.entry_type,
            notify: model.notify,
            size: model.size,
            modified_at: model.modified_at,
            created_at: model.created_at,
            content_type,
            has_thumbnail: false,
            path: model.path,
        }
    }
}

impl Storage {
    /// A storage without a database handle: enough for a local storage. An
    /// S3 storage reads its tree from the rows and needs [`Self::open`].
    pub fn new(model: storage::Model) -> Self {
        let s3 = model.is_s3().then(|| s3::Handle::new(&model, None));
        Self { model, s3 }
    }

    /// A storage of either backend; `db` is where an S3 storage reads its
    /// tree (ADR 0021 decision 4) — the caller's pool, so the task runner
    /// and the web runtime each use their own.
    pub fn open(model: storage::Model, db: &sea_orm::DatabaseConnection) -> Self {
        let s3 = model
            .is_s3()
            .then(|| s3::Handle::new(&model, Some(db.clone())));
        Self { model, s3 }
    }

    /// Whether the content lives in S3 (no local paths, no symlinks).
    pub fn is_s3(&self) -> bool {
        self.s3.is_some()
    }

    /// Find a storage by ID in the database
    #[instrument(skip(db))]
    pub async fn find_by_id(
        db: &sea_orm::DatabaseConnection,
        id: Uuid,
    ) -> Result<Self, sea_orm::DbErr> {
        let model = storage::Entity::find_by_id(id).one(db).await?;
        model.map(|m| Self::open(m, db)).ok_or_else(|| {
            sea_orm::DbErr::RecordNotFound(format!("Storage with id {} not found", id))
        })
    }

    /// List directory contents from the filesystem for a given subpath within
    /// the storage. Child paths are `<sub_path>/<name>` — the requested path,
    /// also when it leads through a symlinked directory, never its target.
    #[instrument]
    pub async fn list_directory_fs(&self, sub_path: &str) -> io::Result<Vec<DirectoryEntry>> {
        if self.is_s3() {
            return self.s3_list(sub_path).await;
        }
        // Resolve the requested directory safely (rejects traversal).
        let full_path = self.resolve_safe_path(sub_path).await?;
        let dir = sub_path.trim_matches('/');

        let mut read_dir = fs::read_dir(&full_path).await?;
        let mut entries = Vec::new();

        while let Some(entry) = read_dir.next_entry().await? {
            let metadata = entry.metadata().await?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let relative_path = if dir.is_empty() {
                name
            } else {
                format!("{dir}/{name}")
            };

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
                content_type: display_type(None, &relative_path, entry_type),
                has_thumbnail: false,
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
                created_at: metadata
                    .created()
                    .map(chrono::DateTime::<chrono::Utc>::from)
                    .unwrap_or(modified_at),
                modified_at,
            });
        }

        Ok(entries)
    }

    /// Metadata for one entry (`fs::metadata` on the safely resolved path).
    /// `NotFound` means the path does not exist.
    #[instrument]
    pub async fn stat_entry(&self, sub_path: &str) -> io::Result<EntryStat> {
        if self.is_s3() {
            return self.s3_stat_entry(sub_path).await;
        }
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
        if self.is_s3() {
            return self.s3_stat_entry(sub_path).await.is_ok();
        }
        match self.resolve_safe_path(sub_path).await {
            Ok(p) => tokio::fs::try_exists(&p).await.unwrap_or(false),
            Err(_) => false,
        }
    }

    /// Read a whole file's bytes. Used by hashing and the
    /// download/show endpoints.
    #[instrument(skip_all)]
    pub async fn read_file(&self, sub_path: &str) -> io::Result<Vec<u8>> {
        if self.is_s3() {
            return self.s3_read_file(sub_path).await;
        }
        let full_path = self.resolve_safe_path(sub_path).await?;
        fs::read(&full_path).await
    }

    /// Read at most `max_len` leading bytes of a file.
    #[instrument(skip_all)]
    pub async fn read_file_prefix(&self, sub_path: &str, max_len: u64) -> io::Result<Vec<u8>> {
        if self.is_s3() {
            return self.s3_read_file_prefix(sub_path, max_len).await;
        }
        let full_path = self.resolve_safe_path(sub_path).await?;
        read_prefix(&full_path, max_len).await
    }
}

/// Read at most `max_len` leading bytes of the file at `full_path`.
pub(crate) async fn read_prefix(full_path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;

    let file = fs::File::open(full_path).await?;
    let mut buf = Vec::with_capacity(max_len as usize);
    file.take(max_len).read_to_end(&mut buf).await?;
    Ok(buf)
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
mod tests;
