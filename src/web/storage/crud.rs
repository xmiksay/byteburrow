//! Storage CRUD handlers (bodies in `dto.rs`, S3 settings in `s3.rs`).

use super::dto::*;
use super::s3;
use crate::auth::Auth;
use crate::config::Config;
use crate::entity::storage::StorageBackend;
use crate::entity::{entry, storage};
use crate::storage::validate_storage_path;
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, Page, Pagination, bad_request, conflict,
    message, not_found, require_admin, require_group_exists, require_storage_access,
    require_user_exists, storage_name_taken, storage_path_taken,
};
use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, Set, TransactionTrait,
};
use std::sync::Arc;
use tracing::instrument;
use uuid::Uuid;
// ---------------------------------------------------------------------------
// Storage CRUD
// ---------------------------------------------------------------------------

/// Create new storage
/// POST /api/storage
#[utoipa::path(
    post,
    path = "/api/storage",
    tag = "storage",
    request_body = CreateStorageRequest,
    responses(
        (status = 200, description = "Storage created", body = StorageResponse),
        (status = 400, description = "Invalid path or S3 settings", body = ErrorResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 409, description = "Storage already exists", body = ErrorResponse),
        (status = 422, description = "The S3 connection check failed", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn create_storage_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateStorageRequest>,
) -> Result<Json<StorageResponse>, ApiError> {
    require_admin(&auth)?;
    let created = create(&state.db, &state.config, payload).await?;
    Ok(Json(StorageResponse::new(created, true)))
}

/// Create a storage from `payload` (the API handler's and `byteburrow
/// storage add`'s logic): every check — an S3 storage's connection check
/// last — then the row, an S3 secret encrypted to it.
pub async fn create(
    db: &DatabaseConnection,
    config: &Config,
    payload: CreateStorageRequest,
) -> Result<storage::Model, ApiError> {
    let s3_settings = match (payload.backend, payload.s3) {
        (StorageBackend::Local, None) => {
            // The directory must exist and be readable.
            validate_storage_path(&payload.path)
                .await
                .map_err(|e| bad_request(e.to_string()))?;
            if storage_path_taken(db, &payload.path).await? {
                return Err(conflict(format!(
                    "Storage with path '{}' already exists",
                    payload.path
                )));
            }
            None
        }
        (StorageBackend::Local, Some(_)) => {
            return Err(bad_request("S3 settings need backend \"s3\""));
        }
        (StorageBackend::S3, None) => {
            return Err(bad_request("An S3 storage needs its s3 settings"));
        }
        (StorageBackend::S3, Some(_)) if !payload.path.is_empty() => {
            return Err(bad_request("An S3 storage has no path"));
        }
        (StorageBackend::S3, Some(req)) => {
            let settings = s3::settings(req, None)?;
            s3::ensure_unique(db, &settings, None).await?;
            Some(settings)
        }
    };
    if storage_name_taken(db, &payload.name).await? {
        return Err(conflict(format!(
            "Storage with name '{}' already exists",
            payload.name
        )));
    }

    // Verify default_user and default_group exist
    require_user_exists(payload.default_user, db).await?;
    require_group_exists(payload.default_group, db).await?;

    let ignore_patterns = payload
        .ignore_patterns
        .unwrap_or_else(|| config.ignore_patterns.join(","));

    let id = crate::entity::new_id();
    let mut new_storage = storage::ActiveModel {
        id: Set(id),
        name: Set(payload.name),
        description: Set(payload.description),
        path: Set(payload.path),
        default_user: Set(payload.default_user),
        default_group: Set(payload.default_group),
        ignore_patterns: Set(ignore_patterns),
        ..Default::default()
    };
    if let Some(settings) = &s3_settings {
        // The network check last, after every cheap one.
        s3::check(settings).await?;
        s3::apply(&mut new_storage, id, settings, &config.secret_key)?;
    }
    let txn = db.begin().await?;
    if let Some(settings) = &s3_settings {
        s3::ensure_unique_locked(&txn, settings, None).await?;
    }
    let created = new_storage.insert(&txn).await?;
    txn.commit().await?;
    Ok(created)
}

/// Get storage by ID
/// GET /api/storage/{id}
#[utoipa::path(
    get,
    path = "/api/storage/{id}",
    tag = "storage",
    params(("id" = Uuid, Path, description = "Storage ID")),
    responses(
        (status = 200, description = "Storage found", body = StorageResponse),
        (status = 403, description = "Access denied to this storage", body = ErrorResponse),
        (status = 404, description = "Storage not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip(state, auth))]
pub(super) async fn get_storage_handler(
    auth: Auth,
    AxumPath(storage_id): AxumPath<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<StorageResponse>, ApiError> {
    let storage = storage::Entity::find_by_id(storage_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found("Storage", storage_id))?;

    require_storage_access(&auth, &storage, &state.db).await?;

    Ok(Json(StorageResponse::new(storage, auth.user.admin)))
}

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
        (status = 422, description = "The S3 connection check failed, or the stored S3 secret no longer decrypts", body = ErrorResponse),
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
    let mut active_storage: storage::ActiveModel = storage.into();

    if let Some(name) = payload.name {
        active_storage.name = Set(name);
    }
    if let Some(description) = payload.description {
        active_storage.description = Set(Some(description));
    }
    if canonical_path != storage_path_before && !storage_was_s3 {
        active_storage.path = Set(canonical_path);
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
    if let Some(settings) = &s3_settings {
        s3::check(settings).await?;
        s3::apply(
            &mut active_storage,
            storage_id,
            settings,
            &state.config.secret_key,
        )?;
    }

    let txn = state.db.begin().await?;
    if let Some(settings) = &s3_settings {
        s3::ensure_unique_locked(&txn, settings, Some(storage_id)).await?;
    }
    let updated_storage = active_storage.update(&txn).await?;
    txn.commit().await?;

    Ok(Json(StorageResponse::new(updated_storage, true)))
}

/// Delete storage
/// DELETE /api/storage/{id}
#[utoipa::path(
    delete,
    path = "/api/storage/{id}",
    tag = "storage",
    params(("id" = Uuid, Path, description = "Storage ID")),
    responses(
        (status = 200, description = "Storage deleted"),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 404, description = "Storage not found", body = ErrorResponse),
        (status = 409, description = "Cannot delete storage with entries", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip(state, auth))]
pub(super) async fn delete_storage_handler(
    auth: Auth,
    AxumPath(storage_id): AxumPath<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<MessageResponse>, ApiError> {
    require_admin(&auth)?;

    let storage = storage::Entity::find_by_id(storage_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found("Storage", storage_id))?;

    let entry_count = entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .count(&state.db)
        .await?;

    if entry_count > 0 {
        return Err(conflict(format!(
            "Cannot delete storage with {} entries. Delete entries first.",
            entry_count
        )));
    }

    // Rows created since the count (inotify, scan) go with their per-hash
    // data instead of being dropped by the cascade alone.
    crate::storage::purge_storage(&state.db, storage_id).await?;
    // Objects the storage leaves in its bucket prefix stay (docs/s3-storage.md).
    crate::storage::s3::forget_client(storage_id);

    Ok(message(format!(
        "Storage '{}' deleted successfully",
        storage.name
    )))
}

/// List storages the caller can access (owner, group member, share recipient,
/// or admin — mirrors `require_storage_access`) endpoint
/// GET /api/storage
#[utoipa::path(
    get,
    path = "/api/storage",
    tag = "storage",
    params(Pagination),
    responses(
        (status = 200, description = "Paginated list of accessible storages", body = Page<StorageResponse>),
    ),
    security(("bearer" = []))
)]
#[instrument(skip(state, auth))]
pub(super) async fn list_storages_handler(
    auth: Auth,
    Query(pagination): Query<Pagination>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Page<StorageResponse>>, ApiError> {
    let storages = storage::Entity::find()
        .order_by_asc(storage::Column::Id)
        .all(&state.db)
        .await?;

    // Access is enforced per-row in Rust (mirrors `require_storage_access`),
    // so pagination is applied to the filtered set rather than at the SQL layer.
    let mut accessible = Vec::with_capacity(storages.len());
    for storage in storages {
        if require_storage_access(&auth, &storage, &state.db)
            .await
            .is_ok()
        {
            accessible.push(StorageResponse::new(storage, auth.user.admin));
        }
    }

    let total = accessible.len() as u64;
    let start = (pagination.page_index() * pagination.per_page()) as usize;
    let items = accessible
        .into_iter()
        .skip(start)
        .take(pagination.per_page() as usize)
        .collect();

    Ok(Json(Page::new(items, total, &pagination)))
}
