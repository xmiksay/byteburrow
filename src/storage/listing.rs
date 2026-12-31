//! Directory listings merged from the filesystem, the `entry` rows and
//! thumbnail presence.

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use super::rows::same_version;
use super::{DirectoryEntry, Storage, thumbnail};
use crate::entity::entry;

impl Storage {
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

    /// [`Self::list_visible`] (bounded by how the caller reaches it) merged with
    /// the entries' DB rows (ids, hash, owner) and thumbnail presence (one
    /// query for the whole listing).
    pub async fn list_directory(
        &self,
        db: &sea_orm::DatabaseConnection,
        sub_path: &str,
        access: &super::PathAccess,
    ) -> Result<Vec<DirectoryEntry>, sea_orm::DbErr> {
        let fs_entries = self
            .list_visible(sub_path, access)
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
                // The stored type describes the row's version: a file
                // changed on disk since (its re-hash still pending) keeps
                // the display-only name hint until it is re-typed.
                if fs_entry.entry_type == db_entry.entry_type
                    && same_version(
                        (fs_entry.size, fs_entry.modified_at),
                        (db_entry.size, db_entry.modified_at),
                    )
                {
                    fs_entry.content_type = db_entry.content_type;
                }

                result.push(fs_entry);
            } else {
                // Entry exists only in FS
                tracing::debug!("Extra file in FS (not in DB): {}", fs_entry.path);
                result.push(fs_entry);
            }
        }

        // Any remaining entries in db_map exist only in DB
        for (path, _) in db_map {
            tracing::debug!("Extra file in DB (not in FS): {}", path);
        }

        let with_thumbs =
            thumbnail::present(db, result.iter().filter_map(|e| e.hash.clone()).collect()).await?;
        for entry in &mut result {
            entry.has_thumbnail = entry.hash.as_ref().is_some_and(|h| with_thumbs.contains(h));
        }
        Ok(result)
    }
}
