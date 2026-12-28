//! Meta endpoints: health and version.

use super::AppState;
use axum::{Json, extract::State};
use sea_orm::{ConnectionTrait, Statement};
use serde::Serialize;
use std::sync::Arc;

/// Health check response.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct HealthResponse {
    /// Overall service status (always `ok` if the process is serving).
    pub status: String,
    /// Service identifier.
    pub service: String,
    /// Database connectivity: `ok` or `error`.
    pub database: String,
}

/// Build/version response.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct VersionResponse {
    /// Embedded git commit hash of the running binary.
    pub commit: String,
    /// Cargo package version.
    pub version: String,
}

/// Health check endpoint (no auth required)
#[utoipa::path(
    get,
    path = "/api/health",
    tag = "meta",
    responses((status = 200, description = "Service health", body = HealthResponse)),
)]
pub async fn health_handler(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    let db_backend = state.db.get_database_backend();
    let db_status = match state
        .db
        .execute_raw(Statement::from_string(db_backend, "SELECT 1"))
        .await
    {
        Ok(_) => "ok",
        Err(e) => {
            tracing::error!("Health check database error: {}", e);
            "error"
        }
    };

    Json(HealthResponse {
        status: "ok".to_string(),
        service: "byteburrow".to_string(),
        database: db_status.to_string(),
    })
}

/// Version endpoint
#[utoipa::path(
    get,
    path = "/api/version",
    tag = "meta",
    responses((status = 200, description = "Build/version info", body = VersionResponse)),
)]
pub async fn version_handler() -> Json<VersionResponse> {
    Json(VersionResponse {
        commit: env!("GIT_COMMIT").to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}
