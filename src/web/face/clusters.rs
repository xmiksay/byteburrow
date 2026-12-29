//! "Who is this?" (ADR 0020 decision 6): clusters of unknown faces, named
//! at once — every face of the cluster the caller may change becomes a
//! confirmed exemplar of the contact — or thinned out by removing a face
//! that does not belong (pinned as "not a known person").
//!
//! Clusters are recomputed in the background, so a name request carries
//! the `revision` (a digest of the member ids the caller saw listed) and
//! is refused with 409 once the cluster's membership changed — a cluster
//! that grew or merged since is never confirmed wholesale unseen.

use super::{FACE_HASH, FaceResponse, queue_followups, writable_face};
use crate::auth::Auth;
use crate::entity::face;
use crate::face::sync_face_meta;
use crate::web::access::ContentAccess;
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, Page, Pagination, conflict, forbidden,
    message, not_found, require_admin, require_contact_exists,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Statement,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;
use uuid::Uuid;

/// Most sample faces per cluster.
const MAX_SAMPLE: u64 = 12;

/// A cluster's revision: a digest of the ids of its members the caller
/// sees (change detection, not security).
const REVISION: &str = r#"md5(string_agg("face"."id"::text, ',' ORDER BY "face"."id"))"#;

/// A cluster of unknown faces, as far as the caller sees it.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ClusterResponse {
    pub id: Uuid,
    /// Faces in the cluster the caller sees.
    pub size: i64,
    /// Its membership as listed; naming it requires this value.
    pub revision: String,
    /// Some of them, oldest first.
    pub faces: Vec<FaceResponse>,
}

/// Pagination + sample size of the cluster list.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ClusterQuery {
    /// 1-based page number (default 1).
    pub page: Option<u64>,
    /// Clusters per page (default 50, capped at 200).
    pub per_page: Option<u64>,
    /// Sample faces per cluster (default 6, at most 12).
    pub sample: Option<u64>,
}

/// Name a cluster as a contact.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct NameClusterRequest {
    pub contact_id: Uuid,
    /// The cluster's `revision` from the list the decision was made on.
    pub revision: String,
}

/// How many faces naming a cluster confirmed.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct NameClusterResponse {
    pub contact_id: Uuid,
    pub named: usize,
}

/// List the clusters of unknown faces, largest first
/// GET /api/face/clusters
#[utoipa::path(
    get,
    path = "/api/face/clusters",
    tag = "face",
    params(ClusterQuery),
    responses(
        (status = 200, description = "Paginated clusters with sample faces", body = Page<ClusterResponse>),
    ),
    security(("bearer" = []))
)]
pub(super) async fn list_clusters_handler(
    auth: Auth,
    Query(query): Query<ClusterQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Page<ClusterResponse>>, ApiError> {
    // `size` and `revision` are by the SQL rule, like the face list's
    // `total`: a share recipient whose only hits sit behind a symlink
    // leaving the share sees such a cluster listed with its size but no
    // sample faces (accepted, ADR 0005 amendment).
    let mut access = ContentAccess::load(&auth, &state.db).await?;
    let mut sizes = face::Entity::find()
        .select_only()
        .column(face::Column::ClusterId)
        .column_as(Expr::cust("COUNT(*)"), "size")
        .column_as(Expr::cust(REVISION), "revision")
        .filter(face::Column::ClusterId.is_not_null())
        .group_by(face::Column::ClusterId)
        .order_by_desc(Expr::cust("COUNT(*)"))
        .order_by_asc(face::Column::ClusterId);
    if let Some(f) = access.hash_filter(FACE_HASH, false) {
        sizes = sizes.filter(f);
    }
    let pagination = Pagination {
        page: query.page,
        per_page: query.per_page,
    };
    let paginator = sizes
        .into_tuple::<(Uuid, i64, String)>()
        .paginate(&state.db, pagination.per_page());
    let total = paginator.num_items().await?;
    let page = paginator.fetch_page(pagination.page_index()).await?;
    let sample = query.sample.unwrap_or(6).clamp(1, MAX_SAMPLE);
    let mut items = Vec::with_capacity(page.len());
    for (id, size, revision) in page {
        let faces = visible(&mut access, &state, id, Some(sample), false).await?;
        items.push(ClusterResponse {
            id,
            size,
            revision,
            faces: faces.into_iter().map(FaceResponse::from).collect(),
        });
    }
    Ok(Json(Page::new(items, total, &pagination)))
}

/// The faces of cluster `id` the caller reaches (`write`: may change),
/// oldest first, at most `limit`.
async fn visible(
    access: &mut ContentAccess,
    state: &AppState,
    id: Uuid,
    limit: Option<u64>,
    write: bool,
) -> Result<Vec<face::Model>, ApiError> {
    let mut find = face::Entity::find()
        .filter(face::Column::ClusterId.eq(id))
        .order_by_asc(face::Column::Id);
    if let Some(f) = access.hash_filter(FACE_HASH, write) {
        find = find.filter(f);
    }
    if let Some(limit) = limit {
        find = find.limit(limit);
    }
    let mut faces = find.all(&state.db).await?;
    let hashes: Vec<Vec<u8>> = faces.iter().map(|f| f.hash.clone()).collect();
    if let Some(reachable) = access.reachable_hashes(&hashes, write, &state.db).await? {
        faces.retain(|f| reachable.contains(&f.hash));
    }
    Ok(faces)
}

/// Name a cluster: confirm its faces as this contact
/// POST /api/face/clusters/{id}/name
#[utoipa::path(
    post,
    path = "/api/face/clusters/{id}/name",
    tag = "face",
    params(("id" = Uuid, Path, description = "Cluster ID")),
    request_body = NameClusterRequest,
    responses(
        (status = 200, description = "Faces confirmed, re-match queued", body = NameClusterResponse),
        (status = 400, description = "Unknown contact", body = ErrorResponse),
        (status = 403, description = "No write access to any of its faces", body = ErrorResponse),
        (status = 404, description = "Cluster not found", body = ErrorResponse),
        (status = 409, description = "The cluster changed since it was listed", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn name_cluster_handler(
    auth: Auth,
    Path(id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<NameClusterRequest>,
) -> Result<Json<NameClusterResponse>, ApiError> {
    let contact_id = payload.contact_id;
    require_contact_exists(contact_id, &state.db).await?;
    let mut access = ContentAccess::load(&auth, &state.db).await?;
    let mut current = face::Entity::find()
        .select_only()
        .column_as(Expr::cust(REVISION), "revision")
        .filter(face::Column::ClusterId.eq(id));
    if let Some(f) = access.hash_filter(FACE_HASH, false) {
        current = current.filter(f);
    }
    let current = current
        .into_tuple::<Option<String>>()
        .one(&state.db)
        .await?
        .flatten();
    if current.is_some_and(|r| r != payload.revision) {
        return Err(conflict(
            "The cluster changed since it was listed; reload it",
        ));
    }
    let writable = visible(&mut access, &state, id, None, true).await?;
    if writable.is_empty() {
        return Err(
            if visible(&mut access, &state, id, Some(1), false)
                .await?
                .is_empty()
            {
                not_found("Cluster", id)
            } else {
                forbidden("No write access to the faces of this cluster")
            },
        );
    }
    // The revision check and this update are not one snapshot: a
    // clustering run in between may move every face out, then nothing was
    // named and the caller reloads.
    let ids: Vec<Uuid> = writable.iter().map(|f| f.id).collect();
    let named = state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE face SET contact_id = $2, confirmed = true, pinned = true, cluster_id = NULL \
             WHERE id = ANY($1) AND cluster_id = $3 RETURNING hash",
            [ids.into(), contact_id.into(), id.into()],
        ))
        .await?;
    if named.is_empty() {
        return Err(conflict(
            "The cluster changed since it was listed; reload it",
        ));
    }
    let hashes: BTreeSet<Vec<u8>> = named
        .iter()
        .map(|r| r.try_get::<Vec<u8>>("", "hash"))
        .collect::<Result<_, _>>()?;
    for hash in &hashes {
        sync_face_meta(&state.db, hash, false).await?;
    }
    queue_followups(&state, true).await?;
    Ok(Json(NameClusterResponse {
        contact_id,
        named: named.len(),
    }))
}

/// Remove a face from its cluster: "not this person, not anyone known" —
/// pinned without a contact, so it is never suggested or clustered again.
/// DELETE /api/face/clusters/{id}/faces/{face_id}
#[utoipa::path(
    delete,
    path = "/api/face/clusters/{id}/faces/{face_id}",
    tag = "face",
    params(
        ("id" = Uuid, Path, description = "Cluster ID"),
        ("face_id" = Uuid, Path, description = "Face ID"),
    ),
    responses(
        (status = 200, description = "Face removed from the cluster", body = FaceResponse),
        (status = 403, description = "No write access to the face's file", body = ErrorResponse),
        (status = 404, description = "Face not found in this cluster", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn remove_face_handler(
    auth: Auth,
    Path((id, face_id)): Path<(Uuid, Uuid)>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<FaceResponse>, ApiError> {
    let face = writable_face(&auth, face_id, &state).await?;
    if face.cluster_id != Some(id) {
        return Err(not_found("Face", face_id));
    }
    let mut active: face::ActiveModel = face.into();
    active.contact_id = sea_orm::Set(None);
    active.confirmed = sea_orm::Set(false);
    active.pinned = sea_orm::Set(true);
    active.cluster_id = sea_orm::Set(None);
    let updated = sea_orm::ActiveModelTrait::update(active, &state.db).await?;
    queue_followups(&state, false).await?;
    Ok(Json(FaceResponse::from(updated)))
}

/// Queue a re-clustering of the unknown faces (it also runs after new faces
/// and every decision)
/// POST /api/face/clusters/refresh
#[utoipa::path(
    post,
    path = "/api/face/clusters/refresh",
    tag = "face",
    responses(
        (status = 202, description = "Clustering queued", body = MessageResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn refresh_clusters_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&auth)?;
    queue_followups(&state, false).await?;
    Ok((StatusCode::ACCEPTED, message("Face clustering queued")))
}
