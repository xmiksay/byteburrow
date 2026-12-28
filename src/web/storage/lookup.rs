//! Content-addressed lookups: file meta by hash (thumbnails are public, at
//! `/thumbnail/{hash}/{size}` — `web::thumbnail`).

use crate::auth::Auth;
use crate::entity::meta;
use crate::web::access::require_hash_access;
use crate::web::{ApiError, AppState, ErrorResponse, bad_request, not_found_msg};
use axum::{
    Json,
    extract::{Path as AxumPath, State},
};
use sea_orm::EntityTrait;
use std::sync::Arc;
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
// Meta handler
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
