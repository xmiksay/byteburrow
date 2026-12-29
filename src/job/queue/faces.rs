//! The face tasks (#120, ADR 0020): `faces` per (image, embedding model) for
//! the worker, and core's `face_rematch`, `face_cluster` and
//! `face_backfill`.

use sea_orm::{ConnectionTrait, DbErr};
use serde_json::json;

use super::{
    KIND_FACE_BACKFILL, KIND_FACE_CLUSTER, KIND_FACE_REMATCH, KIND_FACES, OnExisting, enqueue,
};
use crate::face::FaceModel;

/// Queue `model`'s `faces` task for image `hash` (params key: the model
/// identity, so each model is its own task and adding one repeats nothing
/// else). Call it under the hash lock, like [`super::enqueue_content`].
pub async fn enqueue_faces<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    model: &FaceModel,
    on_existing: OnExisting,
) -> Result<(), DbErr> {
    enqueue(
        db,
        hash,
        KIND_FACES,
        json!({ "model_id": model.id, "model_version": model.version }),
        &model.key(),
        on_existing,
    )
    .await
}

/// The model a `faces` task is for (its params key).
pub fn faces_model(params_key: &str) -> Option<FaceModel> {
    byteburrow_worker::api::face_model_by_key(params_key)
}

/// Queue a re-match of the active model's suggestions. Repeated requests
/// while one is pending collapse into it; one requested while it runs
/// makes it run again.
pub async fn enqueue_face_rematch<C: ConnectionTrait>(db: &C) -> Result<(), DbErr> {
    enqueue(db, &[], KIND_FACE_REMATCH, json!({}), "", OnExisting::Rearm).await
}

/// Queue the unknown-face clustering — debounced like the re-match: many
/// new faces while it is pending queue one run.
pub async fn enqueue_face_cluster<C: ConnectionTrait>(db: &C) -> Result<(), DbErr> {
    enqueue(db, &[], KIND_FACE_CLUSTER, json!({}), "", OnExisting::Rearm).await
}

/// Queue the backfill of `model`'s `faces` tasks — once per model: a done
/// backfill stays done (new images are queued as they arrive).
pub async fn enqueue_face_backfill<C: ConnectionTrait>(
    db: &C,
    model: &FaceModel,
) -> Result<(), DbErr> {
    enqueue(
        db,
        &[],
        KIND_FACE_BACKFILL,
        json!({}),
        &model.key(),
        OnExisting::RearmFailed,
    )
    .await
}
