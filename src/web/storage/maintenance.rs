//! Storage maintenance triggers: the per-file hash/processing trigger and
//! the whole-storage scan.

use super::storage_lookup_err;
use crate::auth::Auth;
use crate::job::queue;
use crate::storage::{S3_NO_SCAN, Storage as StorageWrapper};
use crate::web::entries::write_err;
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, bad_request, message, require_admin,
    require_storage_path_write_access, safe_path,
};
use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
    response::IntoResponse,
};
use serde::Deserialize;
use std::sync::Arc;
use tracing::instrument;
use uuid::Uuid;

/// `?path=&mode=` of the hash trigger.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(super) struct HashQuery {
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
    params(("id" = Uuid, Path, description = "Storage ID"), HashQuery),
    responses(
        (status = 200, description = "Processing job queued", body = MessageResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all, fields(path = %query.path))]
pub(super) async fn trigger_hash_handler(
    auth: Auth,
    AxumPath(storage_id): AxumPath<Uuid>,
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
                // Re-detected from the bytes as they are now (the re-hash
                // queued above stores it on the row); an unreadable header
                // keeps the stored type, never a guess from no bytes.
                let header = storage
                    .read_file_prefix(rel, crate::storage::SNIFF_LEN)
                    .await;
                let content_type = match (header, row.content_type.as_deref()) {
                    (Ok(header), _) => crate::storage::detect(&row.path, &header, stat.size),
                    (Err(e), Some(stored)) => {
                        tracing::warn!(path = rel, "header unreadable, keeping stored type: {e}");
                        stored
                    }
                    (Err(e), None) => return Err(write_err(e.into())),
                };
                crate::storage::requeue_content(&state.db, hash, content_type).await?;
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
/// applied. Symlinked directories are not recursed into, so the walk cannot
/// cycle or escape the tree — except, on a storage following external
/// symlinks (ADR 0023), one leading outside the root, each target once per
/// scan (a cycle is skipped and logged).
/// POST /api/storage/{id}/scan
#[utoipa::path(
    post,
    path = "/api/storage/{id}/scan",
    tag = "storage",
    params(("id" = Uuid, Path, description = "Storage ID")),
    responses(
        (status = 200, description = "Scan finished; summary of what was done", body = ScanResponse),
        (status = 400, description = "An S3 storage cannot be scanned", body = ErrorResponse),
        (status = 401, description = "Authentication required", body = ErrorResponse),
        (status = 403, description = "Write access denied to this storage", body = ErrorResponse),
        (status = 404, description = "Storage not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip(state, auth))]
pub(super) async fn scan_storage_handler(
    auth: Auth,
    AxumPath(storage_id): AxumPath<Uuid>,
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
    if storage.is_s3() {
        return Err(bad_request(S3_NO_SCAN));
    }

    let summary = storage.scan(&state.db, "").await.map_err(write_err)?;

    tracing::info!(
        %storage_id,
        created = summary.created,
        queued = summary.queued,
        "Storage scan complete"
    );

    Ok(Json(ScanResponse {
        created: summary.created,
        queued: summary.queued,
    }))
}
