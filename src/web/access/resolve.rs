//! Request-scoped resolution of share roots (#109): checking many entries
//! reached through shares loads each storage once and resolves each share
//! root once, however many entries hang below it.

use crate::entity::storage;
use crate::storage::Storage;
use crate::web::{ApiError, internal};
use sea_orm::{DatabaseConnection, EntityTrait};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::PathBuf;
use uuid::Uuid;

/// Storage wrappers and canonical share roots of one request.
#[derive(Debug, Default)]
pub struct RootCache {
    /// `None`: the storage row is gone.
    storages: HashMap<Uuid, Option<Storage>>,
    /// `None`: the root does not exist or leaves the storage (logged once).
    bounds: HashMap<(Uuid, String), Option<PathBuf>>,
}

impl RootCache {
    /// Whether `path` of storage `storage_id` resolves (following symlinks)
    /// inside the share root `root`. A root that is gone reaches nothing; a
    /// real I/O error (EIO, EACCES) is a 500, not a denial.
    pub async fn within(
        &mut self,
        storage_id: Uuid,
        root: &str,
        path: &str,
        db: &DatabaseConnection,
    ) -> Result<bool, ApiError> {
        let storage = match self.storages.entry(storage_id) {
            Entry::Occupied(o) => o.into_mut(),
            Entry::Vacant(v) => {
                let model = storage::Entity::find_by_id(storage_id).one(db).await?;
                v.insert(model.map(|m| Storage::open(m, db)))
            }
        };
        let Some(storage) = storage.as_ref() else {
            return Ok(false);
        };
        let bound = match self.bounds.entry((storage_id, root.to_string())) {
            Entry::Occupied(o) => o.into_mut(),
            Entry::Vacant(v) => {
                let bound = storage.share_bound(root).await.map_err(|e| {
                    internal(format!("share root {root:?} of storage {storage_id}: {e}"))
                })?;
                if bound.is_none() {
                    tracing::warn!(
                        %storage_id,
                        root,
                        "share root unresolvable; it reaches nothing"
                    );
                }
                v.insert(bound)
            }
        };
        let Some(bound) = bound.as_ref() else {
            return Ok(false);
        };
        storage
            .resolves_under(bound, path)
            .await
            .map_err(|e| internal(format!("resolving {path:?} in storage {storage_id}: {e}")))
    }
}
