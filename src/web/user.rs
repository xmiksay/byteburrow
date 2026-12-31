//! User administration (admin CRUD) and the `/api/user` router; the session
//! endpoints live in `user/session.rs`.

use crate::auth::Auth;
use crate::entity::user;
use crate::web::app_password::validate_account_password;
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, Page, Pagination, bad_request, conflict,
    internal, message, not_found, require_admin, save_or_err, user_name_taken,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;
use uuid::Uuid;

mod session;
pub use session::*;

/// User response (without password)
#[derive(Debug, Serialize, ToSchema)]
pub struct UserResponse {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub username: String,
    pub enabled: bool,
    pub admin: bool,
}

impl From<user::Model> for UserResponse {
    fn from(user: user::Model) -> Self {
        Self {
            id: user.id,
            name: user.name,
            description: user.description,
            username: user.username,
            enabled: user.enabled,
            admin: user.admin,
        }
    }
}

/// Create user request
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateUserRequest {
    pub name: String,
    pub description: Option<String>,
    pub username: String,
    #[schema(value_type = String)]
    pub password: SecretString,
    pub enabled: Option<bool>,
    pub admin: Option<bool>,
}

/// Update user request
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateUserRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub username: Option<String>,
    #[schema(value_type = Option<String>)]
    pub password: Option<SecretString>,
    pub enabled: Option<bool>,
    pub admin: Option<bool>,
}

/// Create user router with all user-related endpoints
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/login", post(login_handler))
        .route("/logout", post(logout_handler))
        .route("/me", get(me_handler))
        .route("/", get(list_users_handler).post(create_user_handler))
        .route(
            "/{id}",
            get(get_user_handler)
                .put(update_user_handler)
                .delete(delete_user_handler),
        )
        .route("/{id}/password", post(change_password_handler))
}

// ============================================================================
// CRUD Operations (Admin Only)
// ============================================================================

/// List all users
/// GET /api/user
#[utoipa::path(
    get,
    path = "/api/user",
    tag = "user",
    params(Pagination),
    responses(
        (status = 200, description = "Paginated list of users", body = Page<UserResponse>),
        (status = 403, description = "Admin access required", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn list_users_handler(
    auth: Auth,
    Query(pagination): Query<Pagination>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Page<UserResponse>>, ApiError> {
    require_admin(&auth)?;

    // UUIDv7 ids are time-ordered: a stable insertion-order listing (#93).
    let paginator = user::Entity::find()
        .order_by_asc(user::Column::Id)
        .paginate(&state.db, pagination.per_page());
    let total = paginator.num_items().await?;
    let users = paginator.fetch_page(pagination.page_index()).await?;
    let items = users.into_iter().map(UserResponse::from).collect();

    Ok(Json(Page::new(items, total, &pagination)))
}

/// Get user by ID
/// GET /api/user/{id}
#[utoipa::path(
    get,
    path = "/api/user/{id}",
    tag = "user",
    params(("id" = Uuid, Path, description = "User ID")),
    responses(
        (status = 200, description = "User found", body = UserResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 404, description = "User not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn get_user_handler(
    auth: Auth,
    Path(user_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<UserResponse>, ApiError> {
    require_admin(&auth)?;

    let user = user::Entity::find_by_id(user_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found("User", user_id))?;

    Ok(Json(UserResponse::from(user)))
}

/// Create new user
/// POST /api/user
#[utoipa::path(
    post,
    path = "/api/user",
    tag = "user",
    request_body = CreateUserRequest,
    responses(
        (status = 200, description = "User created", body = UserResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 409, description = "Username already exists", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn create_user_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateUserRequest>,
) -> Result<Json<UserResponse>, ApiError> {
    require_admin(&auth)?;

    if user_name_taken(&state.db, &payload.username).await? {
        return Err(conflict(format!(
            "Username '{}' already exists",
            payload.username
        )));
    }

    validate_account_password(&payload.password)?;

    // Hash password
    let password_hash = Auth::hash_password(payload.password.expose_secret())
        .await
        .map_err(|_| internal("Failed to hash password"))?;

    let new_user = user::ActiveModel {
        name: Set(payload.name),
        description: Set(payload.description),
        username: Set(payload.username),
        password: Set(password_hash),
        enabled: Set(payload.enabled.unwrap_or(true)),
        admin: Set(payload.admin.unwrap_or(false)),
        ..Default::default()
    };

    let created_user = new_user.insert(&state.db).await?;

    Ok(Json(UserResponse::from(created_user)))
}

/// Update user
/// PUT /api/user/{id}
#[utoipa::path(
    put,
    path = "/api/user/{id}",
    tag = "user",
    params(("id" = Uuid, Path, description = "User ID")),
    request_body = UpdateUserRequest,
    responses(
        (status = 200, description = "User updated", body = UserResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 404, description = "User not found", body = ErrorResponse),
        (status = 409, description = "Username already exists", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn update_user_handler(
    auth: Auth,
    Path(user_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<UpdateUserRequest>,
) -> Result<Json<UserResponse>, ApiError> {
    require_admin(&auth)?;

    let user = user::Entity::find_by_id(user_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found("User", user_id))?;

    if let Some(ref new_username) = payload.username
        && new_username != &user.username
        && user_name_taken(&state.db, new_username).await?
    {
        return Err(conflict(format!(
            "Username '{}' already exists",
            new_username
        )));
    }

    if let Some(ref password) = payload.password {
        validate_account_password(password)?;
    }

    // M18: prevent an admin from demoting or disabling themselves if they
    // are the last admin (which would lock out the system).
    let demoting_self = auth.user.id == user_id;
    let removing_admin = payload.admin == Some(false);
    let disabling_self = payload.enabled == Some(false) && demoting_self;
    if demoting_self && (removing_admin || disabling_self) {
        let admins = user::Entity::find()
            .filter(user::Column::Admin.eq(true))
            .filter(user::Column::Enabled.eq(true))
            .all(&state.db)
            .await?;
        if admins.len() <= 1 {
            return Err(bad_request(
                "Cannot demote or disable the last enabled admin",
            ));
        }
    }

    let mut active_user: user::ActiveModel = user.into();

    if let Some(name) = payload.name {
        active_user.name = Set(name);
    }
    if let Some(description) = payload.description {
        active_user.description = Set(Some(description));
    }
    if let Some(username) = payload.username {
        active_user.username = Set(username);
    }
    if let Some(password) = payload.password {
        active_user.password = Set(Auth::hash_password(password.expose_secret())
            .await
            .map_err(|_| internal("Failed to hash password"))?);
    }
    if let Some(enabled) = payload.enabled {
        active_user.enabled = Set(enabled);
    }
    if let Some(admin) = payload.admin {
        active_user.admin = Set(admin);
    }

    let updated_user = save_or_err(active_user, &state.db).await?;

    Ok(Json(UserResponse::from(updated_user)))
}

/// Delete user
/// DELETE /api/user/{id}
#[utoipa::path(
    delete,
    path = "/api/user/{id}",
    tag = "user",
    params(("id" = Uuid, Path, description = "User ID")),
    responses(
        (status = 200, description = "User deleted"),
        (status = 400, description = "Cannot delete own account", body = ErrorResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 404, description = "User not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn delete_user_handler(
    auth: Auth,
    Path(user_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<MessageResponse>, ApiError> {
    require_admin(&auth)?;

    // Prevent deleting yourself
    if auth.user.id == user_id {
        return Err(bad_request("Cannot delete your own account"));
    }

    let user = user::Entity::find_by_id(user_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found("User", user_id))?;

    user::Entity::delete_by_id(user_id).exec(&state.db).await?;

    Ok(message(format!(
        "User '{}' deleted successfully",
        user.username
    )))
}
