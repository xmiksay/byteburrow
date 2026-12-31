//! Faces, clusters and contacts (#26, #120, ADR 0020).
//!
//! * [`contact`](crate::entity::contact) — a named person.
//! * [`face`](crate::entity::face) — a detected face with the user's
//!   decision: a **confirmed exemplar** (the matching pool), a **pinned**
//!   human label (or "not a known person"), a **machine suggestion**, or an
//!   **unknown** face grouped into a cluster ("Who is this?").
//! * `meta.custom["face_embeddings"]` — the per-file contact array, kept in
//!   sync by [`crate::face::sync_face_meta`].
//!
//! Handlers: [`faces`] (list, assign, confirm), [`clusters`] (list, name,
//! remove a face), [`contacts`]. Crops: a face's `bbox` is normalised to
//! the image as its thumbnails show it (`/thumbnail/{hash}/{size}`), so a
//! client crops the thumbnail with it — core decodes no images.
//!
//! Access rules (#109, `web::access`): a face is visible iff the caller
//! reaches an entry with its hash — a whole storage, or under one of their
//! unexpired shares. Changing a face needs write on such an entry (a
//! writable share suffices); a face the caller does not see is 404, like a
//! missing one. Cluster sizes and samples count only visible faces, naming
//! a cluster changes only the faces the caller may write. Re-match and
//! re-clustering on demand are admin-only. Share tokens reach none of this.

pub mod clusters;
pub mod contacts;
pub mod faces;

use crate::auth::Auth;
use crate::entity::face;
use crate::job::queue;
use crate::web::access::ContentAccess;
use crate::web::{ApiError, AppState, forbidden, not_found};
use axum::{
    Router,
    routing::{delete, get, post, put},
};
use sea_orm::{EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

/// The hash column a face's visibility hangs on ([`ContentAccess::hash_filter`]).
const FACE_HASH: &str = r#""face"."hash""#;

/// A face box, normalised to the EXIF-oriented image (0..1) — crop the
/// image's thumbnail with it.
#[derive(Debug, Clone, Copy, Serialize, utoipa::ToSchema)]
pub struct FaceBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// A detected face. Embeddings are never exposed.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct FaceResponse {
    pub id: Uuid,
    pub contact_id: Option<Uuid>,
    /// Hex-encoded content hash of the image (its thumbnails:
    /// `/thumbnail/{hash}/{size}`).
    pub hash: String,
    /// 0-based index of this face within the image's detection list.
    pub face_index: i32,
    pub bbox: FaceBox,
    /// Detection confidence, 0..1.
    pub score: f32,
    /// Exemplar: part of the matching pool.
    pub confirmed: bool,
    /// Human decision the matcher never overrides (a label, or "not a
    /// known person" without one).
    pub pinned: bool,
    /// The unknown-face cluster it is in.
    pub cluster_id: Option<Uuid>,
}

impl From<face::Model> for FaceResponse {
    fn from(f: face::Model) -> Self {
        Self {
            id: f.id,
            contact_id: f.contact_id,
            hash: hex::encode(&f.hash),
            face_index: i32::from(f.face_index),
            bbox: FaceBox {
                x: f.bbox_x,
                y: f.bbox_y,
                w: f.bbox_w,
                h: f.bbox_h,
            },
            score: f.score,
            confirmed: f.confirmed,
            pinned: f.pinned,
            cluster_id: f.cluster_id,
        }
    }
}

/// A contact to assign; `null` clears the label.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct AssignFaceRequest {
    pub contact_id: Option<Uuid>,
}

/// Confirm a face (or name a cluster) as this contact; for a single face
/// `contact_id` may be omitted to confirm its current label.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ConfirmFaceRequest {
    pub contact_id: Option<Uuid>,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/contacts",
            get(contacts::list_contacts_handler).post(contacts::create_contact_handler),
        )
        .route(
            "/contacts/{id}",
            put(contacts::update_contact_handler).delete(contacts::delete_contact_handler),
        )
        .route("/refs", get(faces::list_faces_handler))
        .route("/refs/{id}/assignment", put(faces::assign_face_handler))
        .route(
            "/refs/{id}/confirm",
            post(faces::confirm_face_handler).delete(faces::unconfirm_face_handler),
        )
        .route("/rematch", post(faces::rematch_handler))
        .route("/clusters", get(clusters::list_clusters_handler))
        .route(
            "/clusters/refresh",
            post(clusters::refresh_clusters_handler),
        )
        .route("/clusters/{id}/name", post(clusters::name_cluster_handler))
        .route(
            "/clusters/{id}/faces/{face_id}",
            delete(clusters::remove_face_handler),
        )
}

/// After a decision changed: re-match the active model's suggestions when
/// the exemplar pool changed (`rematch`), and re-cluster the unknown faces.
async fn queue_followups(state: &AppState, rematch: bool) -> Result<(), ApiError> {
    if rematch {
        queue::enqueue_face_rematch(&state.db).await?;
    }
    queue::enqueue_face_cluster(&state.db, 0).await?;
    queue::wake();
    Ok(())
}

/// The face `face_id`, if the caller may change faces of its file: an admin,
/// whole-storage access, or a writable share whose subtree holds the file
/// (#109). 404 for a face the caller does not see — missing or outside their
/// reach alike, so ids cannot be probed; 403 for one they see read-only.
async fn writable_face(
    auth: &Auth,
    face_id: Uuid,
    state: &AppState,
) -> Result<face::Model, ApiError> {
    let mut access = ContentAccess::load(auth, &state.db).await?;
    let mut find = face::Entity::find_by_id(face_id);
    if let Some(f) = access.hash_filter(FACE_HASH, false) {
        find = find.filter(f);
    }
    let face = find
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found("Face", face_id))?;
    // Write first: the usual caller may change it, so one check decides;
    // only a denial pays for the read check that tells 403 from 404.
    if access.reaches_hash(&face.hash, true, &state.db).await? {
        return Ok(face);
    }
    if access.reaches_hash(&face.hash, false, &state.db).await? {
        return Err(forbidden("Access denied to this content"));
    }
    Err(not_found("Face", face_id))
}
