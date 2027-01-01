//! `PUT /api/storage/{id}`: the storage update handler (split from
//! `crud.rs` by the 400-line cap).

use super::dto::*;
use super::s3;
use crate::auth::Auth;
use crate::entity::storage;
use crate::storage::validate_storage_path;
use crate::web::{
    ApiError, AppState, ErrorResponse, bad_request, conflict, not_found, require_admin,
    require_group_exists, require_user_exists, storage_name_taken, storage_path_taken,
    unprocessable,
};
use axum::{
    Json,
    extract::{Path as AxumPath, State},
};
use sea_orm::sea_query::LockType;
use sea_orm::{ActiveModelTrait, EntityTrait, QuerySelect, Set, TransactionTrait};
use std::sync::Arc;
use tracing::instrument;
use uuid::Uuid;

/// Update storage
/// PUT /api/storage/{id}
#[utoipa::path(
    put,
    path = "/api/storage/{id}",
    tag = "storage",
    params(("id" = Uuid, Path, description = "Storage ID")),
    request_body = UpdateStorageRequest,
    responses(
        (status = 200, description = "Storage updated", body = StorageResponse),
        (status = 400, description = "Invalid path or S3 settings", body = ErrorResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 404, description = "Storage not found", body = ErrorResponse),
        (status = 409, description = "Storage path/name already exists, or an S3 storage with files would change bucket or prefix", body = ErrorResponse),
        (status = 422, description = "The S3 connection check failed, the stored S3 secret no longer decrypts, or an S3 storage would follow external symlinks", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip(state, auth))]
pub(super) async fn update_storage_handler(
    auth: Auth,
    AxumPath(storage_id): AxumPath<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<UpdateStorageRequest>,
) -> Result<Json<StorageResponse>, ApiError> {
    require_admin(&auth)?;

    let storage = storage::Entity::find_by_id(storage_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found("Storage", storage_id))?;

    if storage.is_s3() && payload.follow_external_symlinks == Some(true) {
        return Err(unprocessable(super::crud::NO_S3_SYMLINKS));
    }
    let s3_settings = match (storage.is_s3(), payload.s3) {
        (false, Some(_)) => return Err(bad_request("A local storage has no S3 settings")),
        (true, _) if payload.path.as_deref().is_some_and(|p| !p.is_empty()) => {
            return Err(bad_request("An S3 storage has no path"));
        }
        (true, Some(req)) => {
            let kept = match req.secret_access_key {
                Some(_) => None,
                None => Some(s3::stored_secret(&storage, &state.config.secret_key)?),
            };
            let settings = s3::settings(req, kept)?;
            // Early, before the connection check; again under the lock below.
            s3::ensure_location_kept(&state.db, &storage, &settings).await?;
            s3::ensure_unique(&state.db, &settings, Some(storage.id)).await?;
            Some(settings)
        }
        (_, None) => None,
    };

    // Validate + derive the effective canonical path.
    let current_path_changed = payload.path.as_deref() != Some(storage.path.as_str());
    let effective_path = if let Some(ref new_path) = payload.path {
        new_path.clone()
    } else {
        storage.path.clone()
    };

    if current_path_changed && !storage.is_s3() {
        validate_storage_path(&effective_path)
            .await
            .map_err(|e| bad_request(e.to_string()))?;
    }
    let canonical_path = effective_path;

    if !storage.is_s3()
        && canonical_path != storage.path
        && storage_path_taken(&state.db, &canonical_path).await?
    {
        return Err(conflict(format!(
            "Storage with path '{}' already exists",
            canonical_path
        )));
    }

    // Check name conflict if changed
    if let Some(ref new_name) = payload.name
        && new_name != &storage.name
        && storage_name_taken(&state.db, new_name).await?
    {
        return Err(conflict(format!(
            "Storage with name '{}' already exists",
            new_name
        )));
    }

    // Validate default_user if being changed
    if let Some(user_id) = payload.default_user {
        require_user_exists(user_id, &state.db).await?;
    }

    // Validate default_group if being changed
    if let Some(group_id) = payload.default_group {
        require_group_exists(group_id, &state.db).await?;
    }

    // Capture before `storage.into()` consumes the model (compared below to
    // decide whether `path` is being written at all).
    let storage_path_before = storage.path.clone();
    let storage_was_s3 = storage.is_s3();
    let followed_before = storage.follow_external_symlinks;
    let mut active_storage: storage::ActiveModel = storage.into();

    if let Some(name) = payload.name {
        active_storage.name = Set(name);
    }
    if let Some(description) = payload.description {
        active_storage.description = Set(Some(description));
    }
    let new_local_path =
        (canonical_path != storage_path_before && !storage_was_s3).then_some(canonical_path);
    if let Some(path) = &new_local_path {
        active_storage.path = Set(path.clone());
    }
    if let Some(default_user) = payload.default_user {
        active_storage.default_user = Set(default_user);
    }
    if let Some(default_group) = payload.default_group {
        active_storage.default_group = Set(default_group);
    }
    if let Some(ignore_patterns) = payload.ignore_patterns {
        active_storage.ignore_patterns = Set(ignore_patterns);
    }
    if let Some(dlna) = payload.dlna {
        active_storage.dlna = Set(dlna);
    }
    if let Some(follow) = payload.follow_external_symlinks {
        active_storage.follow_external_symlinks = Set(follow);
    }
    if let Some(settings) = &s3_settings {
        s3::check(settings).await?;
        s3::apply(
            &mut active_storage,
            storage_id,
            settings,
            &state.config.secret_key,
        )?;
    }

    // Every write holds `FOR KEY SHARE` on the row (`storage::lock`); the
    // update locks it `FOR UPDATE` (owner decision, #133): it waits for every
    // write in flight, the check below and the change commit with no write
    // in between, and a write that starts once it is held waits, then sees
    // the new location (if it changed) and is refused. Updates queue on it.
    let txn = state.db.begin().await?;
    let locked = lock_row(&txn, storage_id).await?;
    if let Some(settings) = &s3_settings {
        s3::ensure_location_kept(&txn, &locked, settings).await?;
        s3::ensure_unique_locked(&txn, settings, Some(storage_id)).await?;
    }
    let updated_storage = active_storage.update(&txn).await?;
    txn.commit().await?;

    let follow_changed = updated_storage.follow_external_symlinks != followed_before;
    if followed_before && !updated_storage.follow_external_symlinks {
        // The flag is committed and already refuses every door; rows left
        // behind by a failure here are dropped by the next scan (ADR 0023).
        if let Err(e) = crate::storage::Storage::new(updated_storage.clone())
            .forget_escaping(&state.db)
            .await
        {
            tracing::warn!(%storage_id, error = %e, "Dropping rows behind outside symlinks failed; the next scan drops them");
        }
    }
    if follow_changed || new_local_path.is_some() {
        // inotify holds a snapshot of the storage row per watched entry.
        state.notify_reload.notify_one();
    }

    Ok(Json(StorageResponse::new(updated_storage, true)))
}

/// Storage `id`'s row, locked `FOR UPDATE` for the rest of `txn`.
async fn lock_row(
    txn: &sea_orm::DatabaseTransaction,
    id: Uuid,
) -> Result<storage::Model, ApiError> {
    storage::Entity::find_by_id(id)
        .lock(LockType::Update)
        .one(txn)
        .await?
        .ok_or_else(|| not_found("Storage", id))
}
