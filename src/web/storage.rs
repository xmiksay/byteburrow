//! Storage CRUD, scan and hash triggers, content-addressed meta/thumbnail
//! lookups, and the `/api/storage` router. Entry and file handlers live in
//! `entries.rs` (served to owners, recipients and token holders through
//! `Scope`), share management in `shares.rs`, the browsable index in
//! `index.rs` (ADR 0016).

use crate::auth::Auth;
use crate::entity::{entry, meta, storage};
use crate::job::queue;
use crate::storage::{
    Storage as StorageWrapper, determine_content_type, thumbnail, validate_storage_path,
};
use crate::web::entries::{self, write_err};
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, Page, Pagination, bad_request, conflict,
    forbidden, index, internal, message, not_found, not_found_msg, require_admin,
    require_group_exists, require_storage_access, require_storage_path_access,
    require_storage_path_write_access, require_user_exists, safe_path, save_or_err, shares,
    storage_name_taken, storage_path_taken,
};
use axum::{
    Json, Router,
    extract::{Path as AxumPath, Query, State},
    http::header,
    response::IntoResponse,
    routing::{get, post, put},
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};
use serde::Deserialize;
use std::sync::Arc;
use tokio::fs;
use tracing::instrument;

/// Storage response
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct StorageResponse {
    pub id: i32,
    pub name: String,
    pub description: Option<String>,
    /// Filesystem root of the storage.
    pub path: String,
    pub default_user: i32,
    pub default_group: i32,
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
    pub default_user: i32,
    pub default_group: i32,
    pub ignore_patterns: Option<String>,
}

/// Update storage request (all fields optional)
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateStorageRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub path: Option<String>,
    pub default_user: Option<i32>,
    pub default_group: Option<i32>,
    pub ignore_patterns: Option<String>,
}

/// Meta response
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct MetaResponse {
    pub hash: String,
    pub tags: Vec<i32>,
    pub keywords: Vec<String>,
    pub custom: serde_json::Value,
}

impl From<meta::Model> for MetaResponse {
    fn from(m: meta::Model) -> Self {
        Self {
            hash: hex::encode(&m.hash),
            tags: m.tags,
            keywords: m.keywords,
            custom: m.custom,
        }
    }
}

// ---------------------------------------------------------------------------
// Local helpers (DRY-1: map StorageWrapper errors preserving legacy messages)
// ---------------------------------------------------------------------------

/// Map a `StorageWrapper::find_by_id` DbErr to an ApiError, preserving the
/// legacy "Storage {id} not found" message for the RecordNotFound case (the
/// wrapper's own message is "Storage with id X not found").
pub(crate) fn storage_lookup_err(e: sea_orm::DbErr, storage_id: i32) -> ApiError {
    if matches!(e, sea_orm::DbErr::RecordNotFound(_)) {
        not_found_msg(format!("Storage {} not found", storage_id))
    } else {
        ApiError::Db(e)
    }
}

/// Verify the caller may read content-addressed metadata for `hash`.
///
/// Meta rows are content-addressed and not owned directly, so access is granted
/// when the user can access at least one storage holding an entry with this
/// hash. Admins always pass.
async fn require_hash_access(auth: &Auth, hash: &[u8], state: &AppState) -> Result<(), ApiError> {
    if auth.user.admin {
        return Ok(());
    }

    let entries = entry::Entity::find()
        .filter(entry::Column::Hash.eq(hash.to_vec()))
        .all(&state.db)
        .await?;

    for e in entries {
        let storage = StorageWrapper::find_by_id(&state.db, e.storage_id)
            .await
            .map_err(|err| storage_lookup_err(err, e.storage_id))?;
        if require_storage_path_access(auth, &storage.model, &e.path, &state.db)
            .await
            .is_ok()
        {
            return Ok(());
        }
    }

    Err(forbidden("Access denied to this content"))
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

/// `/api/storage`: every route rejects `.`/`..`/control-char paths — in the
/// URL path and in `?path=` — up front (`safe_path`, ADR 0005).
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(list_storages_handler).post(create_storage_handler))
        .route(
            "/{id}",
            get(get_storage_handler)
                .put(update_storage_handler)
                .delete(delete_storage_handler),
        )
        .route(
            "/{id}/entries",
            get(entries::list_entries_handler)
                .post(entries::create_entry_handler)
                .patch(entries::rename_entry_handler)
                .delete(entries::remove_entry_handler),
        )
        .route(
            "/{id}/entries/tags",
            put(entries::update_entry_tags_handler),
        )
        .route(
            "/{id}/raw/{*path}",
            get(entries::get_raw_handler).put(entries::put_raw_handler),
        )
        .route("/{id}/index", get(index::storage_index_handler))
        .route("/{id}/index/", get(index::storage_index_handler))
        .route("/{id}/index/{*path}", get(index::storage_index_handler))
        .route(
            "/{id}/shares",
            get(shares::list_entry_shares_handler).post(shares::create_share_handler),
        )
        .route("/{id}/hash", post(trigger_hash_handler))
        .route("/{id}/scan", post(scan_storage_handler))
        .route("/thumbnail/{hash}/{size}", get(thumbnail_handler))
        .route("/meta/{hash}", get(get_meta_handler))
        .layer(axum::middleware::from_fn(safe_path::reject_unsafe_paths))
}

// ---------------------------------------------------------------------------
// Meta + thumbnail handlers
// ---------------------------------------------------------------------------

/// Get meta information by hash
/// GET /api/storage/meta/{hash}
#[utoipa::path(
    get,
    path = "/api/storage/meta/{hash}",
    tag = "meta",
    params(
        ("hash" = String, Path, description = "File content hash (hex-encoded)"),
    ),
    responses(
        (status = 200, description = "Meta information", body = MetaResponse),
        (status = 400, description = "Invalid hash format", body = ErrorResponse),
        (status = 404, description = "Meta not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip(auth, state))]
pub(crate) async fn get_meta_handler(
    auth: Auth,
    AxumPath(hash): AxumPath<String>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<MetaResponse>, ApiError> {
    let hash_bytes = hex::decode(&hash).map_err(|_| bad_request("Invalid hex hash format"))?;

    require_hash_access(&auth, &hash_bytes, &state).await?;

    let meta = meta::Entity::find_by_id(hash_bytes)
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found_msg("Meta not found"))?;

    Ok(Json(MetaResponse::from(meta)))
}

/// Thumbnail endpoint - serves thumbnail by entry hash (requires access to a
/// storage entry with this content hash, same gate as `get_meta_handler`)
/// GET /api/storage/thumbnail/{hash}/{size}
#[utoipa::path(
    get,
    path = "/api/storage/thumbnail/{hash}/{size}",
    tag = "thumbnail",
    params(
        ("hash" = String, Path, description = "Entry hash"),
        ("size" = String, Path, description = "Thumbnail size (small, large, mini)"),
    ),
    responses(
        (status = 200, description = "Thumbnail image", content_type = "image/png"),
        (status = 400, description = "Invalid hash or size"),
        (status = 403, description = "Access denied to this content", body = ErrorResponse),
        (status = 404, description = "Thumbnail not found"),
    ),
    security(("bearer" = []))
)]
#[instrument(skip(auth, state))]
pub(crate) async fn thumbnail_handler(
    auth: Auth,
    AxumPath((hash, size)): AxumPath<(String, String)>,
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, ApiError> {
    // Validate hash format (basic validation)
    if hash.is_empty() || hash.len() < 6 || hash.len() > 64 {
        return Err(bad_request("Invalid hash format"));
    }

    // Validate size
    if !thumbnail::SIZES.contains(&size.as_str()) {
        return Err(bad_request("Invalid size"));
    }

    let hash_bytes = hex::decode(&hash).map_err(|_| bad_request("Invalid hex hash format"))?;
    require_hash_access(&auth, &hash_bytes, &state).await?;

    // Construct thumbnail path using the hash and size with distributed directory structure
    let thumbnail_dir = std::path::PathBuf::from(&state.config.thumbnail_storage);
    let thumbnail_path = thumbnail::get_thumbnail_path(&thumbnail_dir, &hash, &size);

    if !thumbnail_path.exists() {
        return Err(not_found_msg("Thumbnail file not found"));
    }

    let thumbnail_data = fs::read(&thumbnail_path)
        .await
        .map_err(|e| internal(format!("Failed to read thumbnail {hash}/{size}: {e}")))?;

    let content_type = determine_content_type(&thumbnail_path, &thumbnail_data);

    Ok(([(header::CONTENT_TYPE, content_type)], thumbnail_data))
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
async fn create_storage_handler(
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
    params(("id" = i32, Path, description = "Storage ID")),
    responses(
        (status = 200, description = "Storage found", body = StorageResponse),
        (status = 403, description = "Access denied to this storage", body = ErrorResponse),
        (status = 404, description = "Storage not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip(state, auth))]
async fn get_storage_handler(
    auth: Auth,
    AxumPath(storage_id): AxumPath<i32>,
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
    params(("id" = i32, Path, description = "Storage ID")),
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
async fn update_storage_handler(
    auth: Auth,
    AxumPath(storage_id): AxumPath<i32>,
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
    params(("id" = i32, Path, description = "Storage ID")),
    responses(
        (status = 200, description = "Storage deleted"),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 404, description = "Storage not found", body = ErrorResponse),
        (status = 409, description = "Cannot delete storage with entries", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip(state, auth))]
async fn delete_storage_handler(
    auth: Auth,
    AxumPath(storage_id): AxumPath<i32>,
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
async fn list_storages_handler(
    auth: Auth,
    Query(pagination): Query<Pagination>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Page<StorageResponse>>, ApiError> {
    let storages = storage::Entity::find().all(&state.db).await?;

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

/// `?path=&mode=` of the hash trigger.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct HashQuery {
    /// File path relative to the storage root.
    #[serde(default)]
    path: String,
    /// Processing mode: "auto" (default), "force", or "hash_only"
    mode: Option<String>,
}

/// Trigger file processing (admin)
/// POST /api/storage/{id}/hash?path=&mode=auto|force|hash_only
#[utoipa::path(
    post,
    path = "/api/storage/{id}/hash",
    tag = "thumbnail",
    params(("id" = i32, Path, description = "Storage ID"), HashQuery),
    responses(
        (status = 200, description = "Processing job queued", body = MessageResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all, fields(path = %query.path))]
pub(crate) async fn trigger_hash_handler(
    auth: Auth,
    AxumPath(storage_id): AxumPath<i32>,
    Query(query): Query<HashQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&auth)?;
    safe_path::validate(&query.path)?;
    let storage = StorageWrapper::find_by_id(&state.db, storage_id)
        .await
        .map_err(|e| storage_lookup_err(e, storage_id))?;
    let rel = query.path.trim_matches('/');

    match query.mode.as_deref() {
        // Re-hash unconditionally; `force` also re-runs metadata extraction.
        Some(mode @ ("force" | "hash_only")) => {
            let row = storage
                .ensure_entry(&state.db, rel)
                .await
                .map_err(write_err)?;
            let stat = storage
                .stat_entry(rel)
                .await
                .map_err(|e| write_err(e.into()))?;
            queue::enqueue_rehash(
                &state.db,
                row.id,
                stat.size,
                stat.modified_at,
                queue::OnExisting::Rearm,
            )
            .await?;
            if let (true, Some(hash)) = (mode == "force", &row.hash) {
                crate::storage::requeue_metadata(&state.db, hash).await?;
            }
            queue::wake();
        }
        // Re-hash only when size/mtime say the file changed.
        _ => {
            storage
                .reconcile_path(&state.db, rel)
                .await
                .map_err(write_err)?;
        }
    }

    Ok(message("Hash calculation queued"))
}

/// Scan summary returned by `POST /api/storage/{id}/scan`.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct ScanResponse {
    /// Number of `entry` rows the scan created.
    pub created: usize,
    /// Number of new or changed files whose hashing was queued.
    pub queued: usize,
}

/// Scan a storage tree (`Storage::scan`, the reconciler for changes made
/// outside ByteBurrow): every non-ignored path gets an `entry` row, files
/// that are new or changed by size + mtime get a queued `hash` task, rows of
/// vanished paths are dropped. Unchanged files are not read.
///
/// This is the explicit replacement for the GET-triggered hashing that used
/// to live in the directory-listing handlers (issue #37): listing endpoints
/// are now side-effect free; only this POST (and the inotify watcher /
/// per-file `POST /{id}/hash/{*path}`) enqueues work.
///
/// Like the inotify initial scan, the walk runs to completion within the
/// request — bounded by the storage tree, with the storage's ignore patterns
/// applied. Symlinked directories are classified as `EntryType::Symlink` and
/// therefore not recursed into, so the walk cannot cycle or escape the tree.
/// POST /api/storage/{id}/scan
#[utoipa::path(
    post,
    path = "/api/storage/{id}/scan",
    tag = "storage",
    params(("id" = i32, Path, description = "Storage ID")),
    responses(
        (status = 200, description = "Scan finished; summary of what was done", body = ScanResponse),
        (status = 401, description = "Authentication required", body = ErrorResponse),
        (status = 403, description = "Write access denied to this storage", body = ErrorResponse),
        (status = 404, description = "Storage not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip(state, auth))]
pub(crate) async fn scan_storage_handler(
    auth: Auth,
    AxumPath(storage_id): AxumPath<i32>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<ScanResponse>, ApiError> {
    let storage = StorageWrapper::find_by_id(&state.db, storage_id)
        .await
        .map_err(|e| storage_lookup_err(e, storage_id))?;

    // A scan mutates `entry` rows across the whole storage and enqueues
    // hashing/metadata-extraction work, so it is gated like the other write endpoints
    // (owner / default-group member / admin) — not with the listing-purpose
    // `require_storage_access`, which a read-only share also satisfies.
    require_storage_path_write_access(&auth, &storage.model, "", &state.db).await?;

    let summary = storage.scan(&state.db, "").await.map_err(write_err)?;

    tracing::info!(
        storage_id,
        created = summary.created,
        queued = summary.queued,
        "Storage scan complete"
    );

    Ok(Json(ScanResponse {
        created: summary.created,
        queued: summary.queued,
    }))
}
