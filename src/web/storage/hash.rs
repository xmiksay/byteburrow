//! Content-addressed meta/thumbnail lookups and the hash/scan triggers.

use super::storage_lookup_err;
use crate::auth::Auth;
use crate::entity::meta;
use crate::job::queue;
use crate::storage::{Storage as StorageWrapper, determine_content_type, thumbnail};
use crate::web::access::require_hash_access;
use crate::web::entries::write_err;
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, bad_request, internal, message,
    not_found_msg, require_admin, require_storage_path_write_access, safe_path,
};
use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
    http::header,
    response::IntoResponse,
};
use sea_orm::EntityTrait;
use serde::Deserialize;
use std::sync::Arc;
use tokio::fs;
use tracing::instrument;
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

    require_hash_access(&auth, &hash_bytes, false, &state.db).await?;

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
    require_hash_access(&auth, &hash_bytes, false, &state.db).await?;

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
