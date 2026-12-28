//! `/api/admin/workers` — worker credentials, admin only (session required,
//! like every admin endpoint — ADR 0014 decision 6). The token is returned
//! once, by create; revoking deletes the row, drops a live connection and
//! returns its leases to the queue.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{delete, get},
};
use chrono::{DateTime, Utc};
use sea_orm::{
    ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, SqlErr,
    TransactionTrait,
};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::auth::{Auth, AuthError, worker as core};
use crate::entity::worker;
use crate::job::queue;
use crate::web::app_password::{expose, validate_name};
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, Page, Pagination, conflict, internal,
    message, not_found, require_admin,
};

/// Routes, nested under `/api/admin`.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/workers",
            get(list_workers_handler).post(create_worker_handler),
        )
        .route("/workers/{id}", delete(revoke_worker_handler))
}

/// OpenAPI fragment, nested into the main `ApiDoc` under `/api/admin`.
#[derive(OpenApi)]
#[openapi(
    paths(list_workers_handler, create_worker_handler, revoke_worker_handler),
    components(schemas(
        CreateWorkerRequest,
        WorkerResponse,
        CreatedWorkerResponse,
        Page<WorkerResponse>,
    ))
)]
pub struct WorkerAdminApi;

/// Create request: a label for the worker host ("gpu-box").
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateWorkerRequest {
    pub name: String,
}

/// A worker as listed — never the token or its hash.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkerResponse {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub created_by: Option<Uuid>,
    /// Last time the worker was connected (refreshed while it is).
    pub last_seen_at: Option<DateTime<Utc>>,
    /// Connected to this server right now.
    pub connected: bool,
}

/// Create response: the only place the plaintext token is ever returned.
#[derive(Debug, Serialize, ToSchema)]
pub struct CreatedWorkerResponse {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    /// The worker token (`BYTEBURROW_WORKER__TOKEN`). Shown once.
    #[schema(value_type = String)]
    #[serde(serialize_with = "expose")]
    pub token: SecretString,
}

/// List the workers
#[utoipa::path(
    get,
    path = "/workers",
    tag = "worker",
    params(Pagination),
    responses(
        (status = 200, description = "Paginated workers (no tokens)", body = Page<WorkerResponse>),
        (status = 401, description = "Not authenticated", body = ErrorResponse),
        (status = 403, description = "Not an admin, or an app password", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn list_workers_handler(
    auth: Auth,
    Query(pagination): Query<Pagination>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Page<WorkerResponse>>, ApiError> {
    require_admin(&auth)?;
    let paginator = worker::Entity::find()
        .order_by_asc(worker::Column::Id)
        .paginate(&state.db, pagination.per_page());
    let total = paginator.num_items().await?;
    let rows = paginator.fetch_page(pagination.page_index()).await?;
    let connected = state.workers.connected();
    let items = rows
        .into_iter()
        .map(|w| WorkerResponse {
            connected: connected.contains(&w.id),
            id: w.id,
            name: w.name,
            created_at: w.created_at,
            created_by: w.created_by,
            last_seen_at: w.last_seen_at,
        })
        .collect();
    Ok(Json(Page::new(items, total, &pagination)))
}

/// Create a worker and its token
#[utoipa::path(
    post,
    path = "/workers",
    tag = "worker",
    request_body = CreateWorkerRequest,
    responses(
        (status = 200, description = "Created; the token is returned only here", body = CreatedWorkerResponse),
        (status = 400, description = "Invalid name", body = ErrorResponse),
        (status = 401, description = "Not authenticated", body = ErrorResponse),
        (status = 403, description = "Not an admin, or an app password", body = ErrorResponse),
        (status = 409, description = "Name already in use", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn create_worker_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateWorkerRequest>,
) -> Result<Json<CreatedWorkerResponse>, ApiError> {
    require_admin(&auth)?;
    let name = validate_name(&payload.name)?;
    let taken = || conflict(format!("Worker '{name}' already exists"));
    let exists = worker::Entity::find()
        .filter(worker::Column::Name.eq(&name))
        .one(&state.db)
        .await?
        .is_some();
    if exists {
        return Err(taken());
    }
    let (row, token) = match core::create(&state.db, name.clone(), Some(auth.user.id)).await {
        Ok(created) => created,
        Err(AuthError::DbError(e)) => {
            return Err(match e.sql_err() {
                Some(SqlErr::UniqueConstraintViolation(_)) => taken(),
                _ => ApiError::Db(e),
            });
        }
        Err(_) => return Err(internal("Failed to generate a worker token")),
    };
    Ok(Json(CreatedWorkerResponse {
        id: row.id,
        name: row.name,
        created_at: row.created_at,
        token,
    }))
}

/// Revoke a worker
#[utoipa::path(
    delete,
    path = "/workers/{id}",
    tag = "worker",
    params(("id" = Uuid, Path, description = "Worker ID")),
    responses(
        (status = 200, description = "Revoked; a live connection is closed", body = MessageResponse),
        (status = 401, description = "Not authenticated", body = ErrorResponse),
        (status = 403, description = "Not an admin, or an app password", body = ErrorResponse),
        (status = 404, description = "No such worker", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
async fn revoke_worker_handler(
    auth: Auth,
    Path(id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<MessageResponse>, ApiError> {
    require_admin(&auth)?;
    if !revoke(&state.db, id).await? {
        return Err(not_found("Worker", id));
    }
    state.workers.close(id);
    Ok(message("Worker revoked"))
}

/// Delete worker `id`, returning its leases to the queue in the same
/// transaction. `false` when there was no such worker. (A live connection
/// in another process notices within its keepalive interval.)
///
/// The worker row is locked first: a live session's claim sets
/// `task.worker_id`, whose FK check takes a key-share lock on that row, so a
/// claim committed before the lock is released below and one after it
/// fails on the deleted row — no task is left leased to nobody.
pub async fn revoke(db: &sea_orm::DatabaseConnection, id: Uuid) -> Result<bool, sea_orm::DbErr> {
    let txn = db.begin().await?;
    let locked = worker::Entity::find_by_id(id)
        .lock_exclusive()
        .one(&txn)
        .await?;
    if locked.is_none() {
        return Ok(false);
    }
    queue::release_worker(&txn, id).await?;
    let res = worker::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    Ok(res.rows_affected > 0)
}
