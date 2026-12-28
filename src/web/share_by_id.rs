//! One share by id, `/api/shares/{id}` (ADR 0016 decision 4): read, update
//! and delete by the shared entry's owner (`require_entry_owner`), never by a
//! recipient — recipients browse through the storage routes. Update and
//! delete need a session, not an app password (a share outlives the
//! credential that made it, ADR 0014).

use crate::auth::Auth;
use crate::entity::{entry, shared};
use crate::web::app_password::require_session;
use crate::web::shares::{
    ShareEntryRequest, ShareResponse, generate_share_token, resolve_share_expiry,
};
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, internal, message, not_found_msg,
    require_entry_owner, save_or_err,
};
use axum::{
    Json,
    extract::{Path, State},
};
use sea_orm::{EntityTrait, Set};
use std::sync::Arc;
use tracing::instrument;
use uuid::Uuid;

/// Load a share and its entry, for the entry's owner.
async fn owned_share(
    auth: &Auth,
    share_id: Uuid,
    db: &sea_orm::DatabaseConnection,
) -> Result<(shared::Model, entry::Model), ApiError> {
    let share = shared::Entity::find_by_id(share_id)
        .one(db)
        .await?
        .ok_or_else(|| not_found_msg("Share not found"))?;
    let row = entry::Entity::find_by_id(share.path_id)
        .one(db)
        .await?
        .ok_or_else(|| internal("Entry not found"))?;
    require_entry_owner(auth, &row, db).await?;
    Ok((share, row))
}

/// Get one share (the entry's owner)
/// GET /api/shares/{share_id}
#[utoipa::path(
    get,
    path = "/api/shares/{share_id}",
    tag = "share",
    params(("share_id" = Uuid, Path, description = "Share ID")),
    responses(
        (status = 200, description = "The share", body = ShareResponse),
        (status = 403, description = "Not the entry's owner", body = ErrorResponse),
        (status = 404, description = "Share not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all)]
pub(crate) async fn get_share_handler(
    auth: Auth,
    Path(share_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<ShareResponse>, ApiError> {
    let (share, row) = owned_share(&auth, share_id, &state.db).await?;
    Ok(Json(
        ShareResponse::from_model(share, row).for_caller(&auth),
    ))
}

/// Update a share
/// PUT /api/shares/{share_id}
#[utoipa::path(
    put,
    path = "/api/shares/{share_id}",
    tag = "share",
    params(("share_id" = Uuid, Path, description = "Share ID")),
    request_body = ShareEntryRequest,
    responses(
        (status = 200, description = "Share updated", body = ShareResponse),
        (status = 400, description = "expires_in_days over 36500", body = ErrorResponse),
        (status = 403, description = "Not the entry's owner, or an app password", body = ErrorResponse),
        (status = 404, description = "Share not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all)]
pub(crate) async fn update_share_handler(
    auth: Auth,
    Path(share_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<ShareEntryRequest>,
) -> Result<Json<ShareResponse>, ApiError> {
    require_session(&auth)?;
    let (share, row) = owned_share(&auth, share_id, &state.db).await?;
    // Keep an existing token: the previously issued link must keep working.
    let token = match (payload.public_link, share.token.clone()) {
        (false, _) => None,
        (true, None) => Some(generate_share_token()),
        (true, existing) => existing,
    };
    let mut active: shared::ActiveModel = share.into();
    active.token = Set(token);
    active.can_write = Set(payload.can_write);
    active.user_ids = Set(payload.user_ids);
    active.group_ids = Set(payload.group_ids);
    // Absent/null keeps the current expiry, so editing other fields of a
    // share never silently drops its expiry; `0` clears it.
    if let Some(days) = payload.expires_in_days {
        active.expires_at = Set(resolve_share_expiry(Some(days))?);
    }
    let updated = save_or_err(active, &state.db).await?;
    Ok(Json(ShareResponse::from_model(updated, row)))
}

/// Delete a share
/// DELETE /api/shares/{share_id}
#[utoipa::path(
    delete,
    path = "/api/shares/{share_id}",
    tag = "share",
    params(("share_id" = Uuid, Path, description = "Share ID")),
    responses(
        (status = 200, description = "Share deleted", body = MessageResponse),
        (status = 403, description = "Not the entry's owner, or an app password", body = ErrorResponse),
        (status = 404, description = "Share not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all)]
pub(crate) async fn delete_share_handler(
    auth: Auth,
    Path(share_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<MessageResponse>, ApiError> {
    require_session(&auth)?;
    owned_share(&auth, share_id, &state.db).await?;
    shared::Entity::delete_by_id(share_id)
        .exec(&state.db)
        .await?;
    Ok(message("Share deleted successfully"))
}
