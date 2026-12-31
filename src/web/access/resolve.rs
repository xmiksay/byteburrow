//! Request-scoped resolution of share roots (#109): checking many entries
//! reached through shares loads each storage once and resolves each share
//! root once, however many entries hang below it.

use crate::entity::storage;
use crate::storage::{ShareBound, Storage};
use crate::web::{ApiError, internal};
use sea_orm::{DatabaseConnection, EntityTrait};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use uuid::Uuid;

/// What a real I/O error (EIO, ESTALE, ELOOP, …) resolving a share root or
/// an entry below it does (ADR 0005). EACCES is no such error: what the
/// server may not resolve is unreachable either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnIoError {
    /// A single-item check (meta, face mutation): a 500.
    Fail,
    /// A listing: logged, and the root (or the entry) reaches nothing, so
    /// the rest of the listing is still returned.
    Skip,
}

/// Storage wrappers and resolved share roots of one request.
#[derive(Debug, Default)]
pub struct RootCache {
    /// `None`: the storage row is gone.
    storages: HashMap<Uuid, Option<Storage>>,
    /// `None`: the root reaches nothing (gone, unresolvable, leaves the
    /// storage, or skipped after an I/O error — logged once).
    bounds: HashMap<(Uuid, String), Option<ShareBound>>,
}

impl RootCache {
    /// Whether `path` of storage `storage_id` resolves (following symlinks)
    /// inside the share root `root`. A root that reaches nothing reaches no
    /// path; a real I/O error is handled by `on_err`.
    pub async fn within(
        &mut self,
        storage_id: Uuid,
        root: &str,
        path: &str,
        on_err: OnIoError,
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
                let bound = match storage.share_bound(root).await {
                    Ok(None) => {
                        tracing::warn!(%storage_id, root, "share root unresolvable; it reaches nothing");
                        None
                    }
                    Ok(bound) => bound,
                    Err(e) if on_err == OnIoError::Skip => {
                        tracing::warn!(
                            %storage_id,
                            root,
                            error = %e,
                            "share root unreadable; skipped in this listing"
                        );
                        None
                    }
                    Err(e) => {
                        return Err(internal(format!(
                            "share root {root:?} of storage {storage_id}: {e}"
                        )));
                    }
                };
                v.insert(bound)
            }
        };
        let Some(bound) = bound.as_ref() else {
            return Ok(false);
        };
        match storage.resolves_under(bound, path).await {
            Ok(inside) => Ok(inside),
            Err(e) if on_err == OnIoError::Skip => {
                tracing::warn!(
                    %storage_id,
                    path,
                    error = %e,
                    "entry unreadable; skipped in this listing"
                );
                Ok(false)
            }
            Err(e) => Err(internal(format!(
                "resolving {path:?} in storage {storage_id}: {e}"
            ))),
        }
    }
}
