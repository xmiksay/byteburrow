//! Storage CRUD handlers and their request/response bodies.

use crate::auth::Auth;
use crate::entity::{entry, storage};
use crate::storage::validate_storage_path;
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, Page, Pagination, bad_request, conflict,
    message, not_found, require_admin, require_group_exists, require_storage_access,
    require_user_exists, save_or_err, storage_name_taken, storage_path_taken,
};
use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
};
use serde::Deserialize;
use std::sync::Arc;
use tracing::instrument;
use uuid::Uuid;
/// Storage response
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct StorageResponse {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    /// Filesystem root of the storage.
    pub path: String,
    pub default_user: Uuid,
    pub default_group: Uuid,
    pub ignore_patterns: String,
}

impl From<storage::Model> for StorageResponse {
    fn from(storage: storage::Model) -> Self {
        Self {
            id: storage.id,
            name: storage.name,
            description: storage.description,
            path: storage.path,
            default_user: storage.default_user,
            default_group: storage.default_group,
            ignore_patterns: storage.ignore_patterns,
        }
    }
}

/// Create storage request
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateStorageRequest {
    pub name: String,
    pub description: Option<String>,
    /// Filesystem directory path.
    pub path: String,
    pub default_user: Uuid,
    pub default_group: Uuid,
    pub ignore_patterns: Option<String>,
}

/// Update storage request (all fields optional)
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateStorageRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub path: Option<String>,
    pub default_user: Option<Uuid>,
    pub default_group: Option<Uuid>,
    pub ignore_patterns: Option<String>,
}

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
        (status = 400, description = "Invalid path", body = ErrorResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 409, description = "Storage already exists", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn create_storage_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateStorageRequest>,
) -> Result<Json<StorageResponse>, ApiError> {
    require_admin(&auth)?;

    // The directory must exist and be readable.
    validate_storage_path(&payload.path)
        .await
        .map_err(|e| bad_request(e.to_string()))?;
    let canonical_path = payload.path;

    // DRY-2: uniqueness checks
    if storage_path_taken(&state.db, &canonical_path).await? {
        return Err(conflict(format!(
            "Storage with path '{}' already exists",
            canonical_path
        )));
    }
    if storage_name_taken(&state.db, &payload.name).await? {
        return Err(conflict(format!(
            "Storage with name '{}' already exists",
            payload.name
        )));
    }

    // Verify default_user and default_group exist
    require_user_exists(payload.default_user, &state.db).await?;
    require_group_exists(payload.default_group, &state.db).await?;

    let ignore_patterns = payload
        .ignore_patterns
        .unwrap_or_else(|| crate::config::Config::get().ignore_patterns.join(","));

    let new_storage = storage::ActiveModel {
        name: Set(payload.name),
        description: Set(payload.description),
        path: Set(canonical_path),
        default_user: Set(payload.default_user),
        default_group: Set(payload.default_group),
        ignore_patterns: Set(ignore_patterns),
        ..Default::default()
    };

    let created_storage = new_storage.insert(&state.db).await?;

    Ok(Json(StorageResponse::from(created_storage)))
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

    Ok(Json(StorageResponse::from(storage)))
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
        (status = 400, description = "Invalid path", body = ErrorResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 404, description = "Storage not found", body = ErrorResponse),
        (status = 409, description = "Storage path/name already exists", body = ErrorResponse),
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

    // Validate + derive the effective canonical path.
    let current_path_changed = payload.path.as_deref() != Some(storage.path.as_str());
    let effective_path = if let Some(ref new_path) = payload.path {
        new_path.clone()
    } else {
        storage.path.clone()
    };

    if current_path_changed {
        validate_storage_path(&effective_path)
            .await
            .map_err(|e| bad_request(e.to_string()))?;
    }
    let canonical_path = effective_path;

    if canonical_path != storage.path && storage_path_taken(&state.db, &canonical_path).await? {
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
    let mut active_storage: storage::ActiveModel = storage.into();

    if let Some(name) = payload.name {
        active_storage.name = Set(name);
    }
    if let Some(description) = payload.description {
        active_storage.description = Set(Some(description));
    }
    if canonical_path != storage_path_before {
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

    let updated_storage = save_or_err(active_storage, &state.db).await?;

    Ok(Json(StorageResponse::from(updated_storage)))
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
            accessible.push(StorageResponse::from(storage));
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
