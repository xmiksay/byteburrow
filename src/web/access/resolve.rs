//! Request-scoped resolution of share roots (#109): checking many entries
//! reached through shares loads each storage once and resolves each share
//! root once, however many entries hang below it.

use super::{ContentAccess, covers};
use crate::entity::{entry, storage};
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

/// A share root as resolved once per request.
#[derive(Debug)]
enum Root {
    Bound(ShareBound),
    /// Gone, unresolvable or leaving the storage (logged once).
    Nothing,
    /// A real I/O error (logged once): skipped by [`OnIoError::Skip`], a
    /// 500 for [`OnIoError::Fail`] however often the root is asked.
    Failed(String),
}

/// Storage wrappers and resolved share roots of one request.
#[derive(Debug, Default)]
pub struct RootCache {
    /// `None`: the storage row is gone.
    storages: HashMap<Uuid, Option<Storage>>,
    bounds: HashMap<(Uuid, String), Root>,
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
                    Ok(Some(bound)) => Root::Bound(bound),
                    Ok(None) => {
                        tracing::warn!(%storage_id, root, "share root unresolvable; it reaches nothing");
                        Root::Nothing
                    }
                    Err(e) => {
                        tracing::warn!(%storage_id, root, error = %e, "share root unreadable");
                        Root::Failed(e.to_string())
                    }
                };
                v.insert(bound)
            }
        };
        let bound = match bound {
            Root::Bound(bound) => bound,
            Root::Nothing => return Ok(false),
            Root::Failed(_) if on_err == OnIoError::Skip => return Ok(false),
            Root::Failed(e) => {
                return Err(internal(format!(
                    "share root {root:?} of storage {storage_id}: {e}"
                )));
            }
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

impl ContentAccess {
    /// [`Self::first_reachable`] preferring a candidate the caller may
    /// change, with whether it is one (an admin's always is). Each (entry,
    /// share root) pair is resolved at most once, `on_err` as there.
    pub async fn reachable_preferring_write<'a>(
        &mut self,
        candidates: impl IntoIterator<Item = &'a entry::Model>,
        on_err: OnIoError,
        db: &DatabaseConnection,
    ) -> Result<Option<(&'a entry::Model, bool)>, ApiError> {
        let Self::Scoped {
            full,
            roots,
            resolved,
        } = self
        else {
            return Ok(candidates.into_iter().next().map(|e| (e, true)));
        };
        let mut readable = None;
        for e in candidates {
            if full.contains(&e.storage_id) {
                return Ok(Some((e, true)));
            }
            for root in roots
                .iter()
                .filter(|r| r.storage_id == e.storage_id && covers(&r.path, &e.path))
            {
                // Once one is readable, only a writable root still matters.
                if !root.can_write && readable.is_some() {
                    continue;
                }
                if resolved
                    .within(e.storage_id, &root.path, &e.path, on_err, db)
                    .await?
                {
                    if root.can_write {
                        return Ok(Some((e, true)));
                    }
                    readable = Some(e);
                }
            }
        }
        Ok(readable.map(|e| (e, false)))
    }
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;
