use crate::entity::entry::{self, EntryType};
use crate::entity::storage;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::PathBuf;
use tokio::fs;
use tracing::instrument;
use uuid::Uuid;

mod content_type;
mod copy;
mod gc;
mod hash;
mod read;
mod reconcile;
mod rename;
mod resolve;
mod rows;
mod temp;
pub mod thumbnail;
mod write;
pub use content_type::determine_content_type;
pub(crate) use content_type::listed_content_type;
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
    /// A file's content type, from its extension (`null` for a directory).
    pub content_type: Option<String>,
    /// Stored thumbnails exist for the content (`/thumbnail/{hash}/{size}`,
    /// every size): `true` only in a DB-merged listing.
    #[serde(default)]
    pub has_thumbnail: bool,
}

impl From<entry::Model> for DirectoryEntry {
    fn from(model: entry::Model) -> Self {
        let content_type = listed_content_type(&model.path, model.entry_type);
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
    pub fn new(model: storage::Model) -> Self {
        Self { model }
    }

    /// Find a storage by ID in the database
    #[instrument(skip(db))]
    pub async fn find_by_id(
        db: &sea_orm::DatabaseConnection,
        id: Uuid,
    ) -> Result<Self, sea_orm::DbErr> {
        let model = storage::Entity::find_by_id(id).one(db).await?;
        model.map(Self::new).ok_or_else(|| {
            sea_orm::DbErr::RecordNotFound(format!("Storage with id {} not found", id))
        })
    }

    /// List directory contents from the filesystem for a given subpath within
    /// the storage. Child paths are `<sub_path>/<name>` — the requested path,
    /// also when it leads through a symlinked directory, never its target.
    #[instrument]
    pub async fn list_directory_fs(&self, sub_path: &str) -> io::Result<Vec<DirectoryEntry>> {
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
                content_type: listed_content_type(&relative_path, entry_type),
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
    /// the entries' DB rows (ids, hash, owner) and thumbnail presence (one
    /// query for the whole listing).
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
        self.with_rows(db, sub_path, fs_entries).await
    }

    /// Merge the filesystem listing `fs_entries` of `sub_path` with the
    /// entries' DB rows and thumbnail presence (see [`Self::list_directory`]).
    pub async fn with_rows(
        &self,
        db: &sea_orm::DatabaseConnection,
        sub_path: &str,
        fs_entries: Vec<DirectoryEntry>,
    ) -> Result<Vec<DirectoryEntry>, sea_orm::DbErr> {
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

        let with_thumbs =
            thumbnail::present(db, result.iter().filter_map(|e| e.hash.clone()).collect()).await?;
        for entry in &mut result {
            entry.has_thumbnail = entry.hash.as_ref().is_some_and(|h| with_thumbs.contains(h));
        }
        Ok(result)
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
