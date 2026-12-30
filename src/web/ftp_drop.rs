//! `/api/user/me/ftp-drops` — the caller manages their own FTP drops
//! (ADR 0018, #96): upload-only FTP credentials bound to one folder of a
//! storage they may write. Like app passwords, managing them needs a login
//! session ([`require_session`]) and is scoped to the caller — admins
//! included; another user's drop is a plain 404.

use crate::auth::Auth;
use crate::entity::{ftp_drop, storage};
use crate::ftp::credential;
use crate::web::app_password::{expose, require_session};
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, Page, Pagination, message, not_found,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{delete, get},
};
use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

/// Routes, nested under `/api/user`.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/me/ftp-drops", get(list_ftp_drops).post(create_ftp_drop))
        .route("/me/ftp-drops/{id}", delete(revoke_ftp_drop))
}

/// OpenAPI fragment, nested into the main `ApiDoc` under `/api/user/me`.
#[derive(OpenApi)]
#[openapi(
    paths(list_ftp_drops, create_ftp_drop, revoke_ftp_drop),
    components(schemas(
        CreateFtpDropRequest,
        FtpDropResponse,
        CreatedFtpDropResponse,
        Page<FtpDropResponse>,
    ))
)]
pub struct FtpDropApi;

/// Create request. `name` becomes the FTP username: 1-32 characters of
/// `a-z 0-9 . _ -` (lowercased), unique.
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateFtpDropRequest {
    pub name: String,
    pub storage_id: Uuid,
    /// Folder inside the storage (`""` or `/` = its root); must exist and be
    /// writable by the caller.
    pub folder: String,
}

/// An FTP drop as listed — never the password or its hash.
#[derive(Debug, Serialize, ToSchema)]
pub struct FtpDropResponse {
    pub id: Uuid,
    /// The drop's name, also its FTP username.
    pub name: String,
    pub storage_id: Uuid,
    pub storage_name: String,
    /// Folder inside the storage (`""` = its root).
    pub folder: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

impl FtpDropResponse {
    fn new(m: ftp_drop::Model, storage_name: String) -> Self {
        Self {
            id: m.id,
            name: m.name,
            storage_id: m.storage_id,
            storage_name,
            folder: m.folder,
            created_at: m.created_at,
            last_used_at: m.last_used_at,
        }
    }
}

/// Create response: the only place the plaintext password is returned.
#[derive(Debug, Serialize, ToSchema)]
pub struct CreatedFtpDropResponse {
    pub id: Uuid,
    /// The FTP username.
    pub name: String,
    pub storage_id: Uuid,
    pub storage_name: String,
    pub folder: String,
    pub created_at: DateTime<Utc>,
    /// The FTP password. Shown once; enter it in the device now.
    #[schema(value_type = String)]
    #[serde(serialize_with = "expose")]
    pub password: SecretString,
}

/// List the caller's FTP drops
#[utoipa::path(
    get,
    path = "/ftp-drops",
    tag = "user",
    params(Pagination),
    responses(
        (status = 200, description = "Paginated FTP drops (no passwords)", body = Page<FtpDropResponse>),
        (status = 401, description = "Not authenticated", body = ErrorResponse),
        (status = 403, description = "Authenticated with an app password", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn list_ftp_drops(
    auth: Auth,
    Query(pagination): Query<Pagination>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Page<FtpDropResponse>>, ApiError> {
    require_session(&auth)?;
    let paginator = ftp_drop::Entity::find()
        .filter(ftp_drop::Column::UserId.eq(auth.user.id))
        .order_by_asc(ftp_drop::Column::Id)
        .find_also_related(storage::Entity)
        .paginate(&state.db, pagination.per_page());
    let total = paginator.num_items().await?;
    let rows = paginator.fetch_page(pagination.page_index()).await?;
    let items = rows
        .into_iter()
        .map(|(d, s)| FtpDropResponse::new(d, s.map(|s| s.name).unwrap_or_default()))
        .collect();
    Ok(Json(Page::new(items, total, &pagination)))
}

/// Create an FTP drop for the caller
#[utoipa::path(
    post,
    path = "/ftp-drops",
    tag = "user",
    request_body = CreateFtpDropRequest,
    responses(
        (status = 200, description = "Created; the password is returned only here", body = CreatedFtpDropResponse),
        (status = 400, description = "Invalid name or folder, or the folder is not a directory", body = ErrorResponse),
        (status = 401, description = "Not authenticated", body = ErrorResponse),
        (status = 403, description = "Authenticated with an app password, or no write access to the folder", body = ErrorResponse),
        (status = 404, description = "No such storage", body = ErrorResponse),
        (status = 409, description = "A drop with this name exists", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn create_ftp_drop(
    auth: Auth,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateFtpDropRequest>,
) -> Result<Json<CreatedFtpDropResponse>, ApiError> {
    require_session(&auth)?;
    let (row, password) = credential::create(
        &state.db,
        auth.user.id,
        payload.storage_id,
        &payload.folder,
        &payload.name,
    )
    .await?;
    let storage_name = storage::Entity::find_by_id(row.storage_id)
        .one(&state.db)
        .await?
        .map(|s| s.name)
        .unwrap_or_default();
    Ok(Json(CreatedFtpDropResponse {
        id: row.id,
        name: row.name,
        storage_id: row.storage_id,
        storage_name,
        folder: row.folder,
        created_at: row.created_at,
        password,
    }))
}

/// Revoke one of the caller's FTP drops
#[utoipa::path(
    delete,
    path = "/ftp-drops/{id}",
    tag = "user",
    params(("id" = Uuid, Path, description = "FTP drop ID")),
    responses(
        (status = 200, description = "Revoked; its FTP sessions are refused from the next command", body = MessageResponse),
        (status = 401, description = "Not authenticated", body = ErrorResponse),
        (status = 403, description = "Authenticated with an app password", body = ErrorResponse),
        (status = 404, description = "No such FTP drop of the caller", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn revoke_ftp_drop(
    auth: Auth,
    Path(id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<MessageResponse>, ApiError> {
    require_session(&auth)?;
    let res = ftp_drop::Entity::delete_many()
        .filter(ftp_drop::Column::Id.eq(id))
        .filter(ftp_drop::Column::UserId.eq(auth.user.id))
        .exec(&state.db)
        .await?;
    if res.rows_affected == 0 {
        return Err(not_found("FTP drop", id));
    }
    Ok(message("FTP drop revoked"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_response_serializes_password_but_debug_redacts_it() {
        let resp = CreatedFtpDropResponse {
            id: Uuid::from_u128(1),
            name: "printer".into(),
            storage_id: Uuid::from_u128(2),
            storage_name: "home".into(),
            folder: "scans".into(),
            created_at: Utc::now(),
            password: SecretString::from("Secretvalue123"),
        };
        let json = serde_json::to_string(&resp).expect("serialize");
        assert!(json.contains("\"password\":\"Secretvalue123\""));
        assert!(!format!("{resp:?}").contains("Secretvalue123"));
    }
}
