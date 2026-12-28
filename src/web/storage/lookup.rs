//! Content-addressed lookups: file meta and stored thumbnails by hash.

use crate::auth::Auth;
use crate::entity::meta;
use crate::storage::{determine_content_type, thumbnail};
use crate::web::access::require_hash_access;
use crate::web::{ApiError, AppState, ErrorResponse, bad_request, internal, not_found_msg};
use axum::{
    Json,
    extract::{Path as AxumPath, State},
    http::header,
    response::IntoResponse,
};
use sea_orm::EntityTrait;
use std::sync::Arc;
use tokio::fs;
use tracing::instrument;
use uuid::Uuid;

/// Meta response
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct MetaResponse {
    pub hash: String,
    pub tags: Vec<Uuid>,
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
pub(super) async fn get_meta_handler(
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
pub(super) async fn thumbnail_handler(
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
