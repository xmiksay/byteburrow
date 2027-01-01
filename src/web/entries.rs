//! Entry and file-content handlers (ADR 0016). Every handler takes a
//! [`Scope`], so the same function serves `/api/storage/{id}/…` (owners,
//! recipients, admins) and `/api/share/…` (share-token holders): JSON routes
//! take the path as a `?path=` query, raw bytes keep it in the URL. All
//! mutations go through the `Storage` write methods (ADR 0011).

use crate::entity::entry::{self, EntryType};
use crate::entity::meta;
use crate::storage::{DirectoryEntry, WriteError};
use crate::web::content::{file_response, read_err};
use crate::web::safe_path::Wildcard;
use crate::web::scope::Scope;
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, bad_request, conflict, forbidden, internal,
    message, not_found_msg,
};
use axum::{
    Json,
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, Method},
    response::Response,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set};
use serde::Deserialize;
use std::sync::Arc;
use tracing::instrument;
use uuid::Uuid;

/// `?path=` of the JSON entry routes; empty = the scope's root.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PathQuery {
    /// Path relative to the storage root (share root for a token holder).
    #[serde(default)]
    pub path: String,
}

/// `?download=1` on the raw route.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RawQuery {
    /// `1`/`true`: `Content-Disposition: attachment` instead of `inline`.
    #[serde(default)]
    pub download: Option<String>,
}

/// Create entry request
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateEntryRequest {
    pub path: String,
    pub entry_type: EntryType,
    /// Watch the new directory with inotify (logged-in callers only).
    #[serde(default)]
    pub notify: bool,
}

/// Rename (move) entry request: the new path.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct RenameEntryRequest {
    pub path: String,
}

/// Update entry tags request
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateEntryTagsRequest {
    pub tags: Vec<Uuid>,
}

/// Directory listing response: the entries under a path.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct DirectoryListingResponse {
    /// The storage; `null` for a share-token holder, who never learns it
    /// (nor the entries' ids or owners).
    pub storage_id: Option<Uuid>,
    /// Normalized (slash-trimmed) directory path, in the caller's view.
    pub path: String,
    pub entries: Vec<DirectoryEntry>,
}

/// Map a failed write-path call (`Storage::put`/`mkdir`/`rename`/`remove`).
pub(crate) fn write_err(e: WriteError) -> ApiError {
    match e {
        WriteError::Io(e) if e.kind() == std::io::ErrorKind::FileTooLarge => {
            ApiError::TooLarge { msg: e.to_string() }
        }
        WriteError::Io(e) => read_err(e),
        WriteError::Db(e) => ApiError::Db(e),
    }
}

/// List a directory
/// GET /api/storage/{id}/entries?path= (or /api/share/entries?path=)
#[utoipa::path(
    get,
    path = "/api/storage/{id}/entries",
    tag = "entry",
    params(("id" = Uuid, Path, description = "Storage ID"), PathQuery),
    responses(
        (status = 200, description = "Directory listing", body = DirectoryListingResponse),
        (status = 400, description = "Not a directory or invalid path", body = ErrorResponse),
        (status = 403, description = "Access denied", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all, fields(path = %q.path))]
pub(crate) async fn list_entries_handler(
    scope: Scope,
    Query(q): Query<PathQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<DirectoryListingResponse>, ApiError> {
    let (path, access) = scope.read_bounded(&q.path, &state.db).await?;
    if scope.storage.kind(&path).await.map_err(read_err)? != EntryType::Directory {
        return Err(bad_request("Not a directory"));
    }
    let entries = scope
        .storage
        .list_directory(&state.db, &path, &access)
        .await
        .map_err(|e| internal(format!("Error listing directory: {e}")))?
        .into_iter()
        .map(|e| scope.client_entry(e))
        .collect();
    Ok(Json(DirectoryListingResponse {
        storage_id: scope.storage_id(),
        path: scope.client_path(&path),
        entries,
    }))
}

/// Create a file or directory
/// POST /api/storage/{id}/entries (or /api/share/entries)
#[utoipa::path(
    post,
    path = "/api/storage/{id}/entries",
    tag = "entry",
    params(("id" = Uuid, Path, description = "Storage ID")),
    request_body = CreateEntryRequest,
    responses(
        (status = 200, description = "Entry created", body = MessageResponse),
        (status = 400, description = "Unsupported entry type, invalid path, or a watch (`notify`) of an S3 storage or of a directory behind a symlink leading outside the storage root", body = ErrorResponse),
        (status = 403, description = "Write access denied", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all, fields(path = %payload.path))]
pub(crate) async fn create_entry_handler(
    scope: Scope,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateEntryRequest>,
) -> Result<Json<MessageResponse>, ApiError> {
    let path = scope.write(&payload.path, &state.db).await?;
    if payload.notify && scope.auth().is_none() {
        return Err(forbidden("Only logged-in users can watch a directory"));
    }
    let storage = &scope.storage;
    if payload.notify
        && let Some(why) = storage.watch_refusal(&path).await.map_err(read_err)?
    {
        return Err(bad_request(why));
    }
    match payload.entry_type {
        EntryType::Directory => {
            storage.mkdir(&state.db, &path).await.map_err(write_err)?;
            if payload.notify {
                storage
                    .set_notify(&state.db, &path, true)
                    .await
                    .map_err(write_err)?;
                // H12: pick up the new watch without waiting for the timer.
                state.notify_reload.notify_one();
            }
        }
        EntryType::File => {
            storage
                .put_bytes(&state.db, &path, &[])
                .await
                .map_err(write_err)?;
        }
        _ => return Err(bad_request("Unsupported entry type")),
    }
    Ok(message("Entry created successfully"))
}

/// Rename (move) a file or directory
/// PATCH /api/storage/{id}/entries?path=old (or /api/share/entries?path=old)
#[utoipa::path(
    patch,
    path = "/api/storage/{id}/entries",
    tag = "entry",
    params(("id" = Uuid, Path, description = "Storage ID"), PathQuery),
    request_body = RenameEntryRequest,
    responses(
        (status = 200, description = "Entry renamed", body = MessageResponse),
        (status = 403, description = "Write access denied", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all, fields(from = %q.path, to = %payload.path))]
pub(crate) async fn rename_entry_handler(
    scope: Scope,
    Query(q): Query<PathQuery>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<RenameEntryRequest>,
) -> Result<Json<MessageResponse>, ApiError> {
    let from = scope.write_entry(&q.path, &state.db).await?;
    let to = scope.write_entry(&payload.path, &state.db).await?;
    scope
        .storage
        .rename(&state.db, &from, &to, false)
        .await
        .map_err(write_err)?;
    Ok(message("Entry renamed successfully"))
}

/// Remove a file or directory
/// DELETE /api/storage/{id}/entries?path= (or /api/share/entries?path=)
#[utoipa::path(
    delete,
    path = "/api/storage/{id}/entries",
    tag = "entry",
    params(("id" = Uuid, Path, description = "Storage ID"), PathQuery),
    responses(
        (status = 200, description = "Entry removed", body = MessageResponse),
        (status = 403, description = "Write access denied", body = ErrorResponse),
        (status = 404, description = "Not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all, fields(path = %q.path))]
pub(crate) async fn remove_entry_handler(
    scope: Scope,
    Query(q): Query<PathQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<MessageResponse>, ApiError> {
    let path = scope.write_entry(&q.path, &state.db).await?;
    scope
        .storage
        .remove(&state.db, &path)
        .await
        .map_err(write_err)?;
    Ok(message("Entry removed successfully"))
}

/// Set the tags on a file or directory
/// PUT /api/storage/{id}/entries/tags?path= (logged-in callers only)
#[utoipa::path(
    put,
    path = "/api/storage/{id}/entries/tags",
    tag = "entry",
    params(("id" = Uuid, Path, description = "Storage ID"), PathQuery),
    request_body = UpdateEntryTagsRequest,
    responses(
        (status = 200, description = "Tags updated", body = MessageResponse),
        (status = 403, description = "Write access denied, or a share token", body = ErrorResponse),
        (status = 404, description = "Entry not found", body = ErrorResponse),
        (status = 409, description = "Entry has not been hashed yet", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all, fields(path = %q.path))]
pub(crate) async fn update_entry_tags_handler(
    scope: Scope,
    Query(q): Query<PathQuery>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<UpdateEntryTagsRequest>,
) -> Result<Json<MessageResponse>, ApiError> {
    // Tags live on the per-hash `meta` row, shared by every copy of the
    // content anywhere: an anonymous token holder must not change them.
    if scope.auth().is_none() {
        return Err(forbidden("Tags cannot be changed through a share link"));
    }
    let path = scope.write(&q.path, &state.db).await?;
    let row = entry::Entity::find()
        .filter(entry::Column::StorageId.eq(scope.storage.model.id))
        .filter(entry::Column::Path.eq(path))
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found_msg("File not found"))?;
    set_entry_tags(&state.db, &row, payload.tags).await?;
    Ok(message("Tags updated successfully"))
}

/// Upsert the `tags` of the `meta` row keyed by `entry.hash` (keywords and
/// custom data kept); 409 if the entry is not hashed yet. Written under the
/// hash lock while an entry still references the content (ADR 0011
/// decision 6), else a concurrent GC could leave the row orphaned.
async fn set_entry_tags(
    db: &sea_orm::DatabaseConnection,
    row: &entry::Model,
    tags: Vec<Uuid>,
) -> Result<(), ApiError> {
    let hash = row
        .hash
        .clone()
        .ok_or_else(|| conflict("Entry has not been hashed yet; tags are unavailable"))?;
    let txn = sea_orm::TransactionTrait::begin(db).await?;
    if !crate::storage::lock_referenced(&txn, &hash).await? {
        return Err(not_found_msg("Entry no longer exists"));
    }
    meta::Entity::insert(meta::ActiveModel {
        hash: Set(hash),
        tags: Set(tags),
        keywords: Set(vec![]),
        custom: Set(serde_json::Value::Object(serde_json::Map::new())),
    })
    .on_conflict(
        sea_orm::sea_query::OnConflict::column(meta::Column::Hash)
            .update_column(meta::Column::Tags)
            .to_owned(),
    )
    .exec(&txn)
    .await?;
    txn.commit().await?;
    Ok(())
}

/// File bytes (Range, ETag, `?download=1` → attachment)
/// GET /api/storage/{id}/raw/{*path} (or /api/share/raw[/{*path}])
#[utoipa::path(
    get,
    path = "/api/storage/{id}/raw/{path}",
    tag = "file",
    params(
        ("id" = Uuid, Path, description = "Storage ID"),
        ("path" = String, Path, description = "File path; every segment percent-encoded"),
        RawQuery,
    ),
    responses(
        (status = 200, description = "File content (detected Content-Type)"),
        (status = 206, description = "Partial content (Range)"),
        (status = 304, description = "Not modified (If-None-Match)"),
        (status = 404, description = "File not found", body = ErrorResponse),
        (status = 416, description = "Range not satisfiable"),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all)]
pub(crate) async fn get_raw_handler(
    scope: Scope,
    Wildcard(client): Wildcard,
    Query(q): Query<RawQuery>,
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let path = scope.read(&client, &state.db).await?;
    let download = matches!(q.download.as_deref(), Some("1" | "true"));
    file_response(
        &state.db,
        &scope.storage,
        &path,
        &method,
        &headers,
        download,
    )
    .await
}

/// Upload file bytes (streamed, hashed while writing)
/// PUT /api/storage/{id}/raw/{*path} (or /api/share/raw/{*path})
#[utoipa::path(
    put,
    path = "/api/storage/{id}/raw/{path}",
    tag = "file",
    params(
        ("id" = Uuid, Path, description = "Storage ID"),
        ("path" = String, Path, description = "File path; every segment percent-encoded"),
    ),
    request_body(content = Vec<u8>, content_type = "application/octet-stream"),
    responses(
        (status = 200, description = "File written", body = MessageResponse),
        (status = 403, description = "Write access denied", body = ErrorResponse),
        (status = 413, description = "Body too large", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all)]
pub(crate) async fn put_raw_handler(
    scope: Scope,
    Wildcard(client): Wildcard,
    State(state): State<Arc<AppState>>,
    body: Body,
) -> Result<Json<MessageResponse>, ApiError> {
    let path = scope.write(&client, &state.db).await?;
    scope
        .storage
        .put(
            &state.db,
            &path,
            body.into_data_stream(),
            state.config.max_upload_bytes,
        )
        .await
        .map_err(write_err)?;
    Ok(message("File updated successfully"))
}
