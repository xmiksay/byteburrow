//! Contacts — named people faces are matched to (#26). The list is global
//! and open to every logged-in user; its face counts cover only faces the
//! caller sees by the SQL rule (#109, [`ContactResponse`]). Creating,
//! renaming and deleting are admin-only.

use super::{FACE_HASH, queue_followups};
use crate::auth::Auth;
use crate::entity::{contact, face};
use crate::face::sync_face_meta;
use crate::web::access::ContentAccess;
use crate::web::{
    ApiError, AppState, ErrorResponse, MessageResponse, bad_request, conflict, message, not_found,
    require_admin,
};
use axum::{
    Json,
    extract::{Path, State},
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Set, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use uuid::Uuid;

/// A named person faces can be matched to.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ContactResponse {
    pub id: Uuid,
    pub name: String,
    /// Faces of this contact that are confirmed exemplars — only faces the
    /// caller sees by the SQL rule (#109: an entry carrying the face's file
    /// in a storage they reach whole or under one of their share roots).
    /// Symlinks are not resolved, so with a symlink leaving a share this is
    /// an upper bound of what the face list shows them.
    pub confirmed_faces: i64,
    /// Faces carrying this contact as a (confirmed, pinned, or suggested)
    /// label — only faces the caller sees by the SQL rule (#109, as
    /// `confirmed_faces`; an upper bound with a symlink leaving a share).
    pub total_faces: i64,
}

/// Create contact request
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateContactRequest {
    pub name: String,
}

/// Rename contact request
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateContactRequest {
    pub name: String,
}

/// List contacts with their face counts
/// GET /api/face/contacts
#[utoipa::path(
    get,
    path = "/api/face/contacts",
    tag = "face",
    responses(
        (status = 200, description = "All contacts", body = Vec<ContactResponse>),
    ),
    security(("bearer" = []))
)]
pub(super) async fn list_contacts_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<ContactResponse>>, ApiError> {
    let contacts = contact::Entity::find()
        .order_by_asc(contact::Column::Name)
        .all(&state.db)
        .await?;
    let access = ContentAccess::load(&auth, &state.db).await?;
    let counts = face_counts(&access, None, &state.db).await?;
    Ok(Json(
        contacts
            .into_iter()
            .map(|c| with_counts(c, &counts))
            .collect(),
    ))
}

/// (confirmed, total) labeled faces per contact (only `only`, if given),
/// counted in SQL over the faces `access` sees by the SQL rule, like the
/// face list's `total`.
async fn face_counts(
    access: &ContentAccess,
    only: Option<Uuid>,
    db: &sea_orm::DatabaseConnection,
) -> Result<HashMap<Uuid, (i64, i64)>, ApiError> {
    let mut counts = face::Entity::find()
        .select_only()
        .column(face::Column::ContactId)
        .column_as(
            Expr::cust(r#"COUNT(*) FILTER (WHERE "face"."confirmed")"#),
            "confirmed",
        )
        .column_as(Expr::cust("COUNT(*)"), "total")
        .filter(face::Column::ContactId.is_not_null())
        .group_by(face::Column::ContactId);
    if let Some(id) = only {
        counts = counts.filter(face::Column::ContactId.eq(id));
    }
    if let Some(f) = access.hash_filter(FACE_HASH, false) {
        counts = counts.filter(f);
    }
    Ok(counts
        .into_tuple::<(Uuid, i64, i64)>()
        .all(db)
        .await?
        .into_iter()
        .map(|(id, confirmed, total)| (id, (confirmed, total)))
        .collect())
}

/// `c` as a response, with its counts from [`face_counts`] (none: zero).
fn with_counts(c: contact::Model, counts: &HashMap<Uuid, (i64, i64)>) -> ContactResponse {
    let (confirmed_faces, total_faces) = counts.get(&c.id).copied().unwrap_or_default();
    ContactResponse {
        id: c.id,
        name: c.name,
        confirmed_faces,
        total_faces,
    }
}

/// Create a contact (a named person)
/// POST /api/face/contacts
#[utoipa::path(
    post,
    path = "/api/face/contacts",
    tag = "face",
    request_body = CreateContactRequest,
    responses(
        (status = 200, description = "Contact created", body = ContactResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 409, description = "Contact name already exists", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn create_contact_handler(
    auth: Auth,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CreateContactRequest>,
) -> Result<Json<ContactResponse>, ApiError> {
    require_admin(&auth)?;

    let name = payload.name.trim().to_string();
    if name.is_empty() {
        return Err(bad_request("Contact name must not be empty"));
    }
    if contact_name_taken(&state.db, &name).await? {
        return Err(conflict(format!(
            "Contact with name '{name}' already exists"
        )));
    }

    let created = contact::ActiveModel {
        name: Set(name),
        ..Default::default()
    }
    .insert(&state.db)
    .await?;

    Ok(Json(ContactResponse {
        id: created.id,
        name: created.name,
        confirmed_faces: 0,
        total_faces: 0,
    }))
}

/// Rename a contact
/// PUT /api/face/contacts/{id}
#[utoipa::path(
    put,
    path = "/api/face/contacts/{id}",
    tag = "face",
    params(("id" = Uuid, Path, description = "Contact ID")),
    request_body = UpdateContactRequest,
    responses(
        (status = 200, description = "Contact renamed", body = ContactResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 404, description = "Contact not found", body = ErrorResponse),
        (status = 409, description = "Contact name already exists", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn update_contact_handler(
    auth: Auth,
    Path(contact_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<UpdateContactRequest>,
) -> Result<Json<ContactResponse>, ApiError> {
    require_admin(&auth)?;

    let existing = contact::Entity::find_by_id(contact_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found("Contact", contact_id))?;

    let name = payload.name.trim().to_string();
    if name.is_empty() {
        return Err(bad_request("Contact name must not be empty"));
    }
    if name != existing.name && contact_name_taken(&state.db, &name).await? {
        return Err(conflict(format!(
            "Contact with name '{name}' already exists"
        )));
    }

    let mut active: contact::ActiveModel = existing.into();
    active.name = Set(name);
    let updated = active.update(&state.db).await?;
    let access = ContentAccess::load(&auth, &state.db).await?;
    let counts = face_counts(&access, Some(updated.id), &state.db).await?;
    Ok(Json(with_counts(updated, &counts)))
}

/// Delete a contact. Its faces go back to the machine's pool (no label,
/// neither confirmed nor pinned): the exemplar pool shrank, so suggestions
/// are re-matched and the unknown faces re-clustered.
/// DELETE /api/face/contacts/{id}
#[utoipa::path(
    delete,
    path = "/api/face/contacts/{id}",
    tag = "face",
    params(("id" = Uuid, Path, description = "Contact ID")),
    responses(
        (status = 200, description = "Contact deleted, re-match queued", body = MessageResponse),
        (status = 403, description = "Admin access required", body = ErrorResponse),
        (status = 404, description = "Contact not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn delete_contact_handler(
    auth: Auth,
    Path(contact_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<MessageResponse>, ApiError> {
    require_admin(&auth)?;

    let existing = contact::Entity::find_by_id(contact_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found("Contact", contact_id))?;

    // The files to resync are the ones this update clears, read in the same
    // statement so a face labelled meanwhile is not missed.
    let txn = state.db.begin().await?;
    let cleared = txn
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE face SET contact_id = NULL, confirmed = false, pinned = false \
             WHERE contact_id = $1 RETURNING hash",
            [contact_id.into()],
        ))
        .await?;
    let hashes: BTreeSet<Vec<u8>> = cleared
        .iter()
        .map(|r| r.try_get::<Vec<u8>>("", "hash"))
        .collect::<Result<_, _>>()?;
    contact::Entity::delete_by_id(contact_id).exec(&txn).await?;
    for hash in &hashes {
        sync_face_meta(&txn, hash, false).await?;
    }
    txn.commit().await?;
    queue_followups(&state, true).await?;

    Ok(message(format!(
        "Contact '{}' deleted; face re-match queued",
        existing.name
    )))
}

/// Contact name uniqueness check (API-level; the table has no unique index).
async fn contact_name_taken(
    db: &sea_orm::DatabaseConnection,
    name: &str,
) -> Result<bool, ApiError> {
    Ok(contact::Entity::find()
        .filter(contact::Column::Name.eq(name))
        .one(db)
        .await?
        .is_some())
}

#[cfg(test)]
#[path = "contacts_tests.rs"]
mod tests;
