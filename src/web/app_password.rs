//! `/api/user/me/app-passwords` — the caller manages their own named
//! per-device app passwords (ADR 0014). There is no admin view of other
//! users' app passwords: another user's id is a plain 404.

use crate::auth::{app_password as core, Auth};
use crate::entity::app_password;
use crate::web::{
    bad_request, internal, message, not_found, ApiError, AppState, ErrorResponse, MessageResponse,
    Page, Pagination,
};
use axum::{
    extract::{Path, Query, State},
    routing::{delete, get},
    Json, Router,
};
use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use std::sync::Arc;
use utoipa::{OpenApi, ToSchema};

/// Longest accepted device name, in characters.
const NAME_MAX_CHARS: usize = 100;

/// Routes, nested under `/api/user`.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/me/app-passwords", get(list_handler).post(create_handler))
        .route("/me/app-passwords/:id", delete(delete_handler))
}

/// OpenAPI fragment, nested into the main `ApiDoc` under `/api/user/me`.
#[derive(OpenApi)]
#[openapi(
    paths(list_handler, create_handler, delete_handler),
    components(schemas(
        CreateAppPasswordRequest,
        AppPasswordResponse,
        CreatedAppPasswordResponse,
        Page<AppPasswordResponse>,
    ))
)]
pub struct AppPasswordApi;

/// Create request: a human label for the device ("Pixel 8 DAVx5").
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateAppPasswordRequest {
    pub name: String,
}

/// An app password as listed — never the token or its hash.
#[derive(Debug, Serialize, ToSchema)]
pub struct AppPasswordResponse {
    pub id: i32,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

impl From<app_password::Model> for AppPasswordResponse {
    fn from(m: app_password::Model) -> Self {
        Self {
            id: m.id,
            name: m.name,
            created_at: m.created_at,
            last_used_at: m.last_used_at,
        }
    }
}

/// Create response: the only place the plaintext token is ever returned.
#[derive(Debug, Serialize, ToSchema)]
pub struct CreatedAppPasswordResponse {
    pub id: i32,
    pub name: String,
    pub created_at: DateTime<Utc>,
    /// The app password. Shown once; store it in the client now.
    #[schema(value_type = String)]
    #[serde(serialize_with = "expose")]
    pub token: SecretString,
}

fn expose<S: Serializer>(secret: &SecretString, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(secret.expose_secret())
}

/// Trim and bound a device name.
pub(crate) fn validate_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(bad_request("Name must not be empty"));
    }
    if name.chars().count() > NAME_MAX_CHARS {
        return Err(bad_request(format!(
            "Name must be at most {NAME_MAX_CHARS} characters"
        )));
    }
    Ok(name.to_string())
}

/// List the caller's app passwords
#[utoipa::path(
    get,
    path = "/app-passwords",
    tag = "user",
    params(Pagination),
    responses(
        (status = 200, description = "Paginated app passwords (no tokens)", body = Page<AppPasswordResponse>),
        (status = 401, description = "Not authenticated", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn list_handler(
    auth: Auth,
    Query(pagination): Query<Pagination>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Page<AppPasswordResponse>>, ApiError> {
    let paginator = app_password::Entity::find()
        .filter(app_password::Column::UserId.eq(auth.user.id))
        .order_by_asc(app_password::Column::Id)
        .paginate(&state.db, pagination.per_page());
    let total = paginator.num_items().await?;
    let rows = paginator.fetch_page(pagination.page_index()).await?;
    let items = rows.into_iter().map(AppPasswordResponse::from).collect();
    Ok(Json(Page::new(items, total, &pagination)))
}

/// Create an app password for the caller
#[utoipa::path(
    post,
    path = "/app-passwords",
    tag = "user",
    request_body = CreateAppPasswordRequest,
    responses(
        (status = 200, description = "Created; the token is returned only here", body = CreatedAppPasswordResponse),
        (status = 400, description = "Invalid name", body = ErrorResponse),
        (status = 401, description = "Not authenticated", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn create_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateAppPasswordRequest>,
) -> Result<Json<CreatedAppPasswordResponse>, ApiError> {
    let name = validate_name(&payload.name)?;
    let (row, token) = core::create(&state.db, auth.user.id, name)
        .await
        .map_err(|e| match e {
            crate::auth::AuthError::DbError(db) => ApiError::Db(db),
            _ => internal("Failed to generate app password"),
        })?;
    Ok(Json(CreatedAppPasswordResponse {
        id: row.id,
        name: row.name,
        created_at: row.created_at,
        token,
    }))
}

/// Revoke one of the caller's app passwords
#[utoipa::path(
    delete,
    path = "/app-passwords/{id}",
    tag = "user",
    params(("id" = i32, Path, description = "App password ID")),
    responses(
        (status = 200, description = "Revoked", body = MessageResponse),
        (status = 401, description = "Not authenticated", body = ErrorResponse),
        (status = 404, description = "No such app password of the caller", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn delete_handler(
    auth: Auth,
    Path(id): Path<i32>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<MessageResponse>, ApiError> {
    let res = app_password::Entity::delete_many()
        .filter(app_password::Column::Id.eq(id))
        .filter(app_password::Column::UserId.eq(auth.user.id))
        .exec(&state.db)
        .await?;
    if res.rows_affected == 0 {
        return Err(not_found("App password", id));
    }
    Ok(message("App password revoked"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_is_trimmed() {
        assert_eq!(validate_name("  phone ").expect("valid"), "phone");
    }

    #[test]
    fn blank_and_overlong_names_are_rejected() {
        assert!(validate_name("   ").is_err());
        assert!(validate_name(&"x".repeat(NAME_MAX_CHARS + 1)).is_err());
        assert!(validate_name(&"ž".repeat(NAME_MAX_CHARS)).is_ok());
    }

    #[test]
    fn created_response_serializes_token_but_debug_redacts_it() {
        let resp = CreatedAppPasswordResponse {
            id: 1,
            name: "phone".into(),
            created_at: Utc::now(),
            token: SecretString::from("bbapp_secretvalue"),
        };
        let json = serde_json::to_string(&resp).expect("serialize");
        assert!(json.contains("\"token\":\"bbapp_secretvalue\""));
        assert!(!format!("{resp:?}").contains("bbapp_secretvalue"));
    }
}
