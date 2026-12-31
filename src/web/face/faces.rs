//! The face list and the per-face decisions: assign, confirm, unconfirm.

use super::{
    AssignFaceRequest, ConfirmFaceRequest, FACE_HASH, FaceResponse, queue_followups, writable_face,
};
use crate::auth::Auth;
use crate::entity::face;
use crate::face::sync_face_meta;
use crate::web::access::{ContentAccess, OnIoError};
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, Page, Pagination, bad_request, message,
    require_admin, require_contact_exists,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

/// Filters + pagination for the face list.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct FaceQuery {
    /// 1-based page number (default 1).
    pub page: Option<u64>,
    /// Items per page (default 50, capped at 200).
    pub per_page: Option<u64>,
    /// Only faces labeled with this contact.
    pub contact_id: Option<Uuid>,
    /// `true` = confirmed exemplars only, `false` = unconfirmed only.
    pub confirmed: Option<bool>,
    /// Only faces with no contact label at all.
    pub unassigned: Option<bool>,
    /// Only the faces of this unknown-face cluster.
    pub cluster_id: Option<Uuid>,
}

/// List detected faces
/// GET /api/face/refs
#[utoipa::path(
    get,
    path = "/api/face/refs",
    tag = "face",
    params(FaceQuery),
    responses(
        (status = 200, description = "Paginated list of detected faces", body = Page<FaceResponse>),
    ),
    security(("bearer" = []))
)]
pub(super) async fn list_faces_handler(
    auth: Auth,
    Query(query): Query<FaceQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Page<FaceResponse>>, ApiError> {
    let mut find = face::Entity::find()
        .order_by_asc(face::Column::Hash)
        .order_by_asc(face::Column::FaceIndex);
    if let Some(contact_id) = query.contact_id {
        find = find.filter(face::Column::ContactId.eq(contact_id));
    }
    if let Some(confirmed) = query.confirmed {
        find = find.filter(face::Column::Confirmed.eq(confirmed));
    }
    if query.unassigned.unwrap_or(false) {
        find = find.filter(face::Column::ContactId.is_null());
    }
    if let Some(cluster_id) = query.cluster_id {
        find = find.filter(face::Column::ClusterId.eq(cluster_id));
    }
    // Only faces of files the caller reaches (#109): in SQL, so the list
    // stays paginated; a share-only hit must also resolve inside its share,
    // so a page may come back short of `per_page` (`total` is by SQL).
    let mut access = ContentAccess::load(&auth, &state.db).await?;
    if let Some(f) = access.hash_filter(FACE_HASH, false) {
        find = find.filter(f);
    }
    let pagination = Pagination {
        page: query.page,
        per_page: query.per_page,
    };
    let paginator = find.paginate(&state.db, pagination.per_page());
    let total = paginator.num_items().await?;
    let mut faces = paginator.fetch_page(pagination.page_index()).await?;
    let hashes: Vec<Vec<u8>> = faces.iter().map(|f| f.hash.clone()).collect();
    if let Some(reachable) = access
        .reachable_hashes(&hashes, false, OnIoError::Skip, &state.db)
        .await?
    {
        faces.retain(|f| reachable.contains(&f.hash));
    }
    let items = faces.into_iter().map(FaceResponse::from).collect();
    Ok(Json(Page::new(items, total, &pagination)))
}

/// Set, replace, or clear a face's human label
/// PUT /api/face/refs/{id}/assignment
#[utoipa::path(
    put,
    path = "/api/face/refs/{id}/assignment",
    tag = "face",
    params(("id" = Uuid, Path, description = "Face ID")),
    request_body = AssignFaceRequest,
    responses(
        (status = 200, description = "Label updated", body = FaceResponse),
        (status = 400, description = "Contact does not exist", body = ErrorResponse),
        (status = 403, description = "No write access to the face's file", body = ErrorResponse),
        (status = 404, description = "Face not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn assign_face_handler(
    auth: Auth,
    Path(face_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<AssignFaceRequest>,
) -> Result<Json<FaceResponse>, ApiError> {
    let face = writable_face(&auth, face_id, &state).await?;
    if let Some(contact_id) = payload.contact_id {
        require_contact_exists(contact_id, &state.db).await?;
    }
    // A human label is pinned so the matcher never overwrites it; clearing
    // it returns the face to the machine's pool (suggestions, clusters). A
    // cleared exemplar leaves the matching pool, so the suggestions are
    // re-matched.
    let was_confirmed = face.confirmed;
    let mut active: face::ActiveModel = face.clone().into();
    active.contact_id = Set(payload.contact_id);
    active.pinned = Set(payload.contact_id.is_some());
    active.cluster_id = Set(None);
    if payload.contact_id.is_none() {
        active.confirmed = Set(false);
    }
    let updated = active.update(&state.db).await?;
    sync_face_meta(&state.db, &face.hash, false).await?;
    queue_followups(&state, was_confirmed).await?;
    Ok(Json(FaceResponse::from(updated)))
}

/// Confirm a face as an exemplar of a contact; the active model's
/// suggestions are re-matched against the grown pool, so naming a person
/// retroactively tags their other photos.
/// POST /api/face/refs/{id}/confirm
#[utoipa::path(
    post,
    path = "/api/face/refs/{id}/confirm",
    tag = "face",
    params(("id" = Uuid, Path, description = "Face ID")),
    request_body = ConfirmFaceRequest,
    responses(
        (status = 200, description = "Face confirmed, re-match queued", body = MessageResponse),
        (status = 400, description = "No contact assigned", body = ErrorResponse),
        (status = 403, description = "No write access to the face's file", body = ErrorResponse),
        (status = 404, description = "Face not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn confirm_face_handler(
    auth: Auth,
    Path(face_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<ConfirmFaceRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let face = writable_face(&auth, face_id, &state).await?;
    if let Some(contact_id) = payload.contact_id {
        require_contact_exists(contact_id, &state.db).await?;
    }
    let contact_id = payload
        .contact_id
        .or(face.contact_id)
        .ok_or_else(|| bad_request("Assign a contact before confirming"))?;
    let mut active: face::ActiveModel = face.clone().into();
    active.contact_id = Set(Some(contact_id));
    active.confirmed = Set(true);
    active.pinned = Set(true);
    active.cluster_id = Set(None);
    active.update(&state.db).await?;
    sync_face_meta(&state.db, &face.hash, false).await?;
    queue_followups(&state, true).await?;
    Ok((StatusCode::OK, message("Face confirmed; re-match queued")))
}

/// Withdraw exemplar status: the label stays (pinned), but the face no
/// longer counts in the matching pool; suggestions are re-matched.
/// DELETE /api/face/refs/{id}/confirm
#[utoipa::path(
    delete,
    path = "/api/face/refs/{id}/confirm",
    tag = "face",
    params(("id" = Uuid, Path, description = "Face ID")),
    responses(
        (status = 200, description = "Exemplar withdrawn, re-match queued", body = MessageResponse),
        (status = 403, description = "No write access to the face's file", body = ErrorResponse),
        (status = 404, description = "Face not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn unconfirm_face_handler(
    auth: Auth,
    Path(face_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<MessageResponse>, ApiError> {
    let face = writable_face(&auth, face_id, &state).await?;
    let mut active: face::ActiveModel = face.into();
    active.confirmed = Set(false);
    active.pinned = Set(true);
    active.update(&state.db).await?;
    queue_followups(&state, true).await?;
    Ok(message("Exemplar withdrawn; re-match queued"))
}

/// Queue a re-match of every suggestion (ADR 0020 decision 5); repeated
/// requests while one is pending collapse into one task.
/// POST /api/face/rematch
#[utoipa::path(
    post,
    path = "/api/face/rematch",
    tag = "face",
    responses(
        (status = 202, description = "Re-match queued", body = MessageResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn rematch_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&auth)?;
    queue_followups(&state, true).await?;
    Ok((StatusCode::ACCEPTED, message("Face re-match queued")))
}
