//! The face tasks (#120, ADR 0020): `faces` per (image, embedding model) for
//! the worker, and core's `face_rematch`, `face_cluster` and
//! `face_backfill`.

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement};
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

/// How long stored results wait for the clustering: a burst of results (an
/// import, a model backfill) queues one pass after it, not a pass each.
pub const CLUSTER_DEBOUNCE_SECS: i64 = 60;

/// Queue the unknown-face clustering, due in `delay_secs` (0 after a user
/// decision, [`CLUSTER_DEBOUNCE_SECS`] after new faces). A pending run is
/// never postponed — only brought forward — so a steady stream of results
/// still clusters every `delay_secs`; a running one is marked for a re-run,
/// due `delay_secs` after this call (like [`OnExisting::Rearm`]).
pub async fn enqueue_face_cluster<C: ConnectionTrait>(
    db: &C,
    delay_secs: i64,
) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO task (id, hash, kind, params, params_key, next_attempt_at) \
         VALUES ($1, '', $2, '{}', '', now() + make_interval(secs => $3::double precision)) \
         ON CONFLICT (hash, kind, params_key) DO UPDATE SET attempts = 0, last_error = NULL, \
         next_attempt_at = CASE WHEN task.status = 'pending' \
             THEN LEAST(task.next_attempt_at, EXCLUDED.next_attempt_at) \
             ELSE EXCLUDED.next_attempt_at END, \
         status = CASE WHEN task.status = 'leased' THEN 'leased' ELSE 'pending' END, \
         lease_until = CASE WHEN task.status = 'leased' THEN task.lease_until END",
        [
            crate::entity::new_id().into(),
            KIND_FACE_CLUSTER.into(),
            delay_secs.max(0).into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Queue the backfill of `model`'s `faces` tasks — once per model: a done
/// backfill stays done while the model stays queued (new images are queued
/// as they arrive). [`forget_face_backfills`] drops it when the model leaves
/// the queued set, so a model coming back is backfilled again.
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

/// Delete the `face_backfill` tasks of every model not in `queued` (call at
/// start, before queueing theirs): images stored while a model is not
/// queued get no task of it, so a model that comes back needs a new
/// backfill, and the missing row is what makes [`enqueue_face_backfill`]
/// queue one.
pub async fn forget_face_backfills<C: ConnectionTrait>(
    db: &C,
    queued: &[FaceModel],
) -> Result<u64, DbErr> {
    let keys: Vec<String> = queued.iter().map(FaceModel::key).collect();
    let res = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM task WHERE kind = $1 AND params_key <> ALL($2)",
            [KIND_FACE_BACKFILL.into(), keys.into()],
        ))
        .await?;
    Ok(res.rows_affected())
}
