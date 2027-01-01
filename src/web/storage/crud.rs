//! Storage CRUD handlers (bodies in `dto.rs`, S3 settings in `s3.rs`, the
//! update in `update.rs`).

use super::dto::*;
use super::s3;
use crate::auth::Auth;
use crate::config::Config;
use crate::entity::storage::StorageBackend;
use crate::entity::{entry, storage};
use crate::storage::validate_storage_path;
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, Page, Pagination, accessible_storages,
    bad_request, conflict, message, not_found, require_admin, require_group_exists,
    require_storage_access, require_user_exists, storage_name_taken, storage_path_taken,
    unprocessable,
};
use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set, TransactionTrait,
};
use std::sync::Arc;
use tracing::instrument;
use uuid::Uuid;
// ---------------------------------------------------------------------------
// Storage CRUD
// ---------------------------------------------------------------------------

/// `follow_external_symlinks` on an S3 storage (422): a bucket has no
/// symlinks (ADR 0023).
pub(super) const NO_S3_SYMLINKS: &str = "An S3 storage has no symlinks to follow";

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
        (status = 422, description = "The S3 connection check failed, or an S3 storage would follow external symlinks", body = ErrorResponse),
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
    if payload.follow_external_symlinks && payload.backend == StorageBackend::S3 {
        return Err(unprocessable(NO_S3_SYMLINKS));
    }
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
        dlna: Set(payload.dlna),
        follow_external_symlinks: Set(payload.follow_external_symlinks),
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
    let mut find = storage::Entity::find().order_by_asc(storage::Column::Id);
    if let Some(condition) = accessible_storages(&auth, &state.db).await? {
        find = find.filter(condition);
    }
    let total = find.clone().count(&state.db).await?;
    let per_page = pagination.per_page();
    let items = find
        .offset(pagination.page_index() * per_page)
        .limit(per_page)
        .all(&state.db)
        .await?
        .into_iter()
        .map(|s| StorageResponse::new(s, auth.user.admin))
        .collect();

    Ok(Json(Page::new(items, total, &pagination)))
}
