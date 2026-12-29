//! Storing a worker's `faces` result (ADR 0020 decision 2): the faces into
//! `face` (once per image — a second model reuses them), the embeddings into
//! `face_embedding`, and — for the active model — the new faces matched at
//! once, all in one transaction fenced on the worker still holding the task.

use byteburrow_worker::api::FacesResult;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Set, Statement, TransactionTrait,
};
use uuid::Uuid;

use super::matching::{Selection, apply, decisions};
use super::{FaceModel, FaceSettings, index, sync_face_meta, vector_literal};
use crate::entity::face;
use crate::job::queue;

/// What became of a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    /// Stored (or the content is gone) and the task completed.
    Done,
    /// The worker no longer holds the task: nothing stored.
    LeaseLost,
    /// The image already has a different number of faces (another model's
    /// detection stored meanwhile): nothing stored, the retry is assigned
    /// the stored faces.
    Mismatch,
}

/// Store `result` — already validated for `model` — for `hash`, completing
/// task `task_id` of `worker_id`.
pub async fn store(
    db: &DatabaseConnection,
    hash: &[u8],
    model: &FaceModel,
    result: &FacesResult,
    settings: &FaceSettings,
    (task_id, worker_id): (Uuid, Uuid),
) -> anyhow::Result<Stored> {
    index::ensure(db, model).await?;
    let txn = db.begin().await?;
    // The hash lock before the task row, in the order a GC takes them.
    let referenced = crate::storage::lock_referenced(&txn, hash).await?;
    if !queue::complete_for_worker(&txn, task_id, worker_id).await? {
        return Ok(Stored::LeaseLost);
    }
    let mut cluster = false;
    if referenced {
        let existing: Vec<Uuid> = face::Entity::find()
            .select_only()
            .column(face::Column::Id)
            .filter(face::Column::Hash.eq(hash.to_vec()))
            .order_by_asc(face::Column::FaceIndex)
            .into_tuple()
            .all(&txn)
            .await?;
        let ids = if existing.is_empty() {
            insert_faces(&txn, hash, result).await?
        } else if existing.len() == result.faces.len() {
            existing
        } else {
            return Ok(Stored::Mismatch);
        };
        for (id, f) in ids.iter().zip(&result.faces) {
            txn.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO face_embedding (face_id, model_id, model_version, dim, embedding) \
                 VALUES ($1, $2, $3, $4, $5::halfvec) \
                 ON CONFLICT (face_id, model_id, model_version) \
                 DO UPDATE SET dim = EXCLUDED.dim, embedding = EXCLUDED.embedding",
                [
                    (*id).into(),
                    model.id.into(),
                    model.version.into(),
                    i32::try_from(model.dim).unwrap_or(i32::MAX).into(),
                    vector_literal(&f.embedding).into(),
                ],
            ))
            .await?;
        }
        if *model == settings.active && !ids.is_empty() {
            let decided = decisions(&txn, model, settings.params, Selection::Ids(&ids)).await?;
            apply(&txn, &decided, false).await?;
            cluster = decided.iter().any(|d| d.decided.is_none());
            if cluster {
                queue::enqueue_face_cluster(&txn, queue::CLUSTER_DEBOUNCE_SECS).await?;
            }
        }
        if !ids.is_empty() {
            sync_face_meta(&txn, hash, true).await?;
        }
    }
    txn.commit().await?;
    if cluster {
        queue::wake();
    }
    Ok(Stored::Done)
}

async fn insert_faces<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    result: &FacesResult,
) -> Result<Vec<Uuid>, sea_orm::DbErr> {
    let mut ids = Vec::with_capacity(result.faces.len());
    for (i, f) in result.faces.iter().enumerate() {
        let row = face::ActiveModel {
            hash: Set(hash.to_vec()),
            face_index: Set(i16::try_from(i).unwrap_or(i16::MAX)),
            bbox_x: Set(f.bbox.x),
            bbox_y: Set(f.bbox.y),
            bbox_w: Set(f.bbox.w),
            bbox_h: Set(f.bbox.h),
            landmarks: Set(f.landmarks.iter().flatten().copied().collect()),
            score: Set(f.score),
            detector_id: Set(result.detector.id.clone()),
            detector_version: Set(result.detector.version.clone()),
            contact_id: Set(None),
            confirmed: Set(false),
            pinned: Set(false),
            cluster_id: Set(None),
            ..Default::default()
        }
        .insert(db)
        .await?;
        ids.push(row.id);
    }
    Ok(ids)
}
