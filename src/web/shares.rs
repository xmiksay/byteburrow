//! Share management (ADR 0016 decisions 1, 3, 4): shares of an entry
//! (`/api/storage/{id}/shares?path=`), the caller's own shares and the shares
//! granted to them (`/api/shares`, `/api/shares/with-me`), one share by id
//! (`/api/shares/{id}`, login required). Content access through a share is
//! not here: recipients use the `/api/storage/{sid}/…` routes and token
//! holders the `/api/share/…` routes (`share_token.rs`), both served by
//! `entries.rs` through `Scope`.

use crate::auth::Auth;
use crate::entity::{entry, shared};
use crate::storage::{Storage, WriteError, thumbnail};
use crate::web::app_password::require_session;
use crate::web::entries::{PathQuery, write_err};
use crate::web::share_by_id;
use crate::web::{
    ApiError, AppState, ErrorResponse, bad_request, not_found_msg, require_entry_owner,
    require_storage_path_access, safe_path, user_group_ids,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, QueryFilter, Set, sea_query::Expr,
};
use serde::Deserialize;
use std::sync::Arc;
use tracing::instrument;
use uuid::Uuid;

/// `/api/shares` (login required).
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(list_my_shares_handler))
        .route("/with-me", get(list_shares_with_me_handler))
        .route(
            "/{share_id}",
            get(share_by_id::get_share_handler)
                .put(share_by_id::update_share_handler)
                .delete(share_by_id::delete_share_handler),
        )
}

/// Share entry request
///
/// The same body is used for create (`POST`) and update (`PUT`); both apply
/// the fields with replace semantics — except an absent expiry on update.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ShareEntryRequest {
    pub can_write: bool,
    /// Days until the share expires, counted from now: a positive value sets
    /// `expires_at = now + days`, `0` means never (issue #9 / B8). `null` or
    /// absent means never on create and *keeps the current expiry* on update.
    #[schema(minimum = 0, maximum = 36500)]
    pub expires_in_days: Option<u64>,
    pub public_link: bool,
    pub user_ids: Vec<Uuid>,
    pub group_ids: Vec<Uuid>,
}

/// Share response
///
/// `token` is the public-link token (`/s/{token}/`): a share identifier, not
/// a secret (ADR 0016), returned to the entry's owner on every read so the
/// link can be copied at any time — but not to an app password (ADR 0014);
/// recipients (`with-me`) get only `has_public_link`. `storage_id` + `path` locate the shared entry:
/// recipients browse it with the `/api/storage/{storage_id}/…` routes.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct ShareResponse {
    pub id: Uuid,
    pub storage_id: Uuid,
    pub path: String,
    /// `File` or `Directory`.
    pub entry_type: entry::EntryType,
    pub owner_id: Uuid,
    pub token: Option<String>,
    pub has_public_link: bool,
    pub can_write: bool,
    pub user_ids: Vec<Uuid>,
    pub group_ids: Vec<Uuid>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// The shared entry's content hash, as in a listing (`null` for a
    /// directory or content not hashed yet).
    pub hash: Option<Vec<u8>>,
    /// Stored thumbnails exist for `hash` (`/thumbnail/{hash}/{size}`):
    /// looked up only in `with-me`, where a single-file share has no
    /// listing to say so; `false` elsewhere.
    pub has_thumbnail: bool,
}

impl ShareResponse {
    pub fn from_model(m: shared::Model, e: entry::Model) -> Self {
        Self {
            id: m.id,
            storage_id: e.storage_id,
            path: e.path,
            entry_type: e.entry_type,
            owner_id: m.owner_id,
            has_public_link: m.token.is_some(),
            token: m.token,
            can_write: m.can_write,
            user_ids: m.user_ids,
            group_ids: m.group_ids,
            expires_at: m.expires_at,
            created_at: m.created_at,
            hash: e.hash,
            has_thumbnail: false,
        }
    }

    /// The response as `auth` may see it: an app password never reads a
    /// public-link token (ADR 0014 decision 6) — the session-only UI does.
    pub fn for_caller(self, auth: &Auth) -> Self {
        if auth.via_app_password {
            Self {
                token: None,
                ..self
            }
        } else {
            self
        }
    }
}

/// The longest expiry a share may get: 100 years.
pub(crate) const MAX_EXPIRES_IN_DAYS: u64 = 36_500;

/// Resolve a share's absolute expiry from `expires_in_days` (shared by create
/// and update so their semantics cannot drift, issue #9 / B8). More than
/// [`MAX_EXPIRES_IN_DAYS`] is a 400, never an overflow panic.
pub(crate) fn resolve_share_expiry(
    expires_in_days: Option<u64>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, ApiError> {
    match expires_in_days {
        None | Some(0) => Ok(None),
        Some(days) if days > MAX_EXPIRES_IN_DAYS => Err(bad_request(format!(
            "expires_in_days must be at most {MAX_EXPIRES_IN_DAYS}"
        ))),
        Some(days) => Ok(Some(
            chrono::Utc::now() + chrono::Duration::days(days.cast_signed()),
        )),
    }
}

/// A fresh public-link token (UUIDv4, 122 random bits — unguessable, so a
/// link reaches only whom it was handed to; stored plain, ADR 0016).
pub(crate) fn generate_share_token() -> String {
    uuid::Uuid::new_v4().as_simple().to_string()
}

async fn entry_at(
    db: &sea_orm::DatabaseConnection,
    storage_id: Uuid,
    path: &str,
) -> Result<Option<entry::Model>, ApiError> {
    Ok(entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await?)
}

/// List the shares of an entry
/// GET /api/storage/{id}/shares?path=
#[utoipa::path(
    get,
    path = "/api/storage/{id}/shares",
    tag = "share",
    params(("id" = Uuid, Path, description = "Storage ID"), PathQuery),
    responses((status = 200, description = "Shares of the entry", body = Vec<ShareResponse>)),
    security(("bearer" = []))
)]
#[instrument(skip_all, fields(path = %q.path))]
pub(crate) async fn list_entry_shares_handler(
    auth: Auth,
    Path(id): Path<Uuid>,
    Query(q): Query<PathQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<ShareResponse>>, ApiError> {
    safe_path::validate(&q.path)?;
    let path = q.path.trim_matches('/');
    // Authorize before looking anything up: no probing of foreign paths.
    let storage = Storage::find_by_id(&state.db, id).await?;
    require_storage_path_access(&auth, &storage.model, path, &state.db).await?;
    let Some(row) = entry_at(&state.db, id, path).await? else {
        return Ok(Json(vec![]));
    };
    require_entry_owner(&auth, &row, &state.db).await?;
    let shares = shared::Entity::find()
        .filter(shared::Column::PathId.eq(row.id))
        .all(&state.db)
        .await?;
    Ok(Json(
        shares
            .into_iter()
            .map(|s| ShareResponse::from_model(s, row.clone()).for_caller(&auth))
            .collect(),
    ))
}

/// Share an entry
/// POST /api/storage/{id}/shares?path=
#[utoipa::path(
    post,
    path = "/api/storage/{id}/shares",
    tag = "share",
    params(("id" = Uuid, Path, description = "Storage ID"), PathQuery),
    request_body = ShareEntryRequest,
    responses(
        (status = 200, description = "Share created", body = ShareResponse),
        (status = 400, description = "expires_in_days over 36500", body = ErrorResponse),
        (status = 403, description = "Not the entry's owner, or an app password", body = ErrorResponse),
        (status = 404, description = "Path not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
#[instrument(skip_all, fields(path = %q.path))]
pub(crate) async fn create_share_handler(
    auth: Auth,
    Path(id): Path<Uuid>,
    Query(q): Query<PathQuery>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<ShareEntryRequest>,
) -> Result<Json<ShareResponse>, ApiError> {
    // A share outlives the credential that made it, so no app password (ADR 0014).
    require_session(&auth)?;
    safe_path::validate(&q.path)?;
    let expires_at = resolve_share_expiry(payload.expires_in_days)?;
    let path = q.path.trim_matches('/');
    let storage = Storage::find_by_id(&state.db, id).await?;
    // Authorize before the lookup and `ensure_entry`, which inserts a row:
    // no creating rows in, or probing, a storage the caller cannot see.
    require_storage_path_access(&auth, &storage.model, path, &state.db).await?;
    // Track the entry if it exists on disk but has no row yet (an explicit
    // mutation, unlike the side-effect free listings — issue #37).
    let row = match entry_at(&state.db, id, path).await? {
        Some(row) => row,
        None => storage
            .ensure_entry(&state.db, path)
            .await
            .map_err(|e| match e {
                WriteError::Io(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    not_found_msg("Path not found")
                }
                other => write_err(other),
            })?,
    };
    require_entry_owner(&auth, &row, &state.db).await?;

    let created = shared::ActiveModel {
        path_id: Set(row.id),
        owner_id: Set(auth.user.id),
        token: Set(payload.public_link.then(generate_share_token)),
        can_write: Set(payload.can_write),
        user_ids: Set(payload.user_ids),
        group_ids: Set(payload.group_ids),
        expires_at: Set(expires_at),
        created_at: Set(chrono::Utc::now()),
        ..Default::default()
    }
    .insert(&state.db)
    .await?;

    Ok(Json(ShareResponse::from_model(created, row)))
}

/// List the shares the caller created
/// GET /api/shares
#[utoipa::path(
    get,
    path = "/api/shares",
    tag = "share",
    responses((status = 200, description = "The caller's shares", body = Vec<ShareResponse>)),
    security(("bearer" = []))
)]
#[instrument(skip_all)]
pub(crate) async fn list_my_shares_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<ShareResponse>>, ApiError> {
    // Keyed off the authoritative `owner_id` (issue #32 / G1).
    let rows = shared::Entity::find()
        .find_also_related(entry::Entity)
        .filter(shared::Column::OwnerId.eq(auth.user.id))
        .all(&state.db)
        .await?;
    Ok(Json(
        rows.into_iter()
            .filter_map(|(s, e)| e.map(|e| ShareResponse::from_model(s, e).for_caller(&auth)))
            .collect(),
    ))
}

/// List the shares granted to the caller (directly or via a group)
/// GET /api/shares/with-me
#[utoipa::path(
    get,
    path = "/api/shares/with-me",
    tag = "share",
    responses((status = 200, description = "Shares granted to the caller", body = Vec<ShareResponse>)),
    security(("bearer" = []))
)]
#[instrument(skip_all)]
pub(crate) async fn list_shares_with_me_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<ShareResponse>>, ApiError> {
    let user_id = auth.user.id;
    let groups = user_group_ids(&state.db, user_id).await?;
    let now = chrono::Utc::now();
    let rows = shared::Entity::find()
        .find_also_related(entry::Entity)
        .filter(
            Condition::any()
                .add(Expr::cust_with_expr("$1 = ANY(user_ids)", user_id))
                .add(Expr::cust_with_expr("group_ids && $1", groups)),
        )
        .all(&state.db)
        .await?;
    let mut shares: Vec<ShareResponse> = rows
        .into_iter()
        .filter(|(s, _)| !s.is_expired(now))
        .filter_map(|(s, e)| e.map(|e| ShareResponse::from_model(s, e)))
        // A recipient learns that a public link exists, not the link.
        .map(|r| ShareResponse { token: None, ..r })
        .collect();
    let with_thumbs = thumbnail::present(
        &state.db,
        shares.iter().filter_map(|s| s.hash.clone()).collect(),
    )
    .await?;
    for share in &mut shares {
        share.has_thumbnail = share.hash.as_ref().is_some_and(|h| with_thumbs.contains(h));
    }
    Ok(Json(shares))
}

#[cfg(test)]
mod tests {
    use super::resolve_share_expiry;

    // Issue #9 / B8: create and update share one expiry contract.
    #[test]
    fn positive_days_sets_future_expiry() {
        let before = chrono::Utc::now();
        let expiry = resolve_share_expiry(Some(7))
            .expect("in range")
            .expect("positive days must yield an expiry");
        let expected = before + chrono::Duration::days(7);
        assert!((expiry - expected).num_seconds().abs() <= 1);
        assert!(expiry > before);
    }

    #[test]
    fn zero_or_absent_days_never_expire() {
        assert_eq!(resolve_share_expiry(Some(0)).expect("ok"), None);
        assert_eq!(resolve_share_expiry(None).expect("ok"), None);
    }

    #[test]
    fn huge_days_are_refused_not_a_panic() {
        assert!(resolve_share_expiry(Some(super::MAX_EXPIRES_IN_DAYS)).is_ok());
        assert!(resolve_share_expiry(Some(super::MAX_EXPIRES_IN_DAYS + 1)).is_err());
        assert!(resolve_share_expiry(Some(u64::MAX)).is_err());
    }
}
