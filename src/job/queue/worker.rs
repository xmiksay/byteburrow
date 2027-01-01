//! The queue as a connected worker sees it (#118): leases recorded with the
//! worker that holds them (`task.worker_id`), so its data requests and
//! messages reach only its own tasks, and released at once when it
//! disconnects.

use std::time::Duration;

use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement};
use uuid::Uuid;

use super::{MAX_ATTEMPTS, lease};
use crate::entity::task;

/// Claim up to `max` due tasks of `kinds` for `worker_id` — `faces` tasks
/// only of the `face_models` (keys) it serves, `thumbnails` tasks only of
/// content whose type its `thumbnail_types` (announced patterns) cover — or
/// that no worker's announced type covers any more, to drop it. The
/// effective set is read only when `kinds` has `thumbnails`.
pub async fn claim_for_worker<C: ConnectionTrait>(
    db: &C,
    kinds: &[&str],
    worker_id: Uuid,
    max: u64,
    face_models: &[String],
    thumbnail_types: &[String],
) -> Result<Vec<task::Model>, DbErr> {
    let like = |types: &[String]| {
        types
            .iter()
            .map(|t| crate::job::thumbnail_types::like_pattern(t))
            .collect()
    };
    let filter = match kinds.contains(&super::KIND_THUMBNAILS) {
        true => Some(lease::ThumbnailFilter {
            mine: like(thumbnail_types),
            effective: like(&crate::job::thumbnail_types::effective(db).await?),
        }),
        false => None,
    };
    let worker = Some(worker_id);
    lease::claim_as(db, kinds, None, max, worker, face_models, filter).await
}

/// The task `task_id` if `worker_id` holds its unexpired lease.
pub async fn leased_to<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    worker_id: Uuid,
) -> Result<Option<task::Model>, DbErr> {
    held(db, task_id, worker_id, "").await
}

async fn held<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    worker_id: Uuid,
    lock: &str,
) -> Result<Option<task::Model>, DbErr> {
    task::Model::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "SELECT * FROM task WHERE id = $1 AND worker_id = $2 \
               AND status = 'leased' AND lease_until > now(){lock}"
        ),
        [task_id.into(), worker_id.into()],
    ))
    .one(db)
    .await
}

/// Complete `task_id` if `worker_id` holds its unexpired lease. Fenced on
/// ownership, not on one exact `lease_until` like [`lease::complete`]: the
/// worker's result and its heartbeats are separate requests, so a heartbeat
/// may renew the lease while the result is in flight. The row is locked, so
/// a concurrent renew or release waits. The re-read model carries the
/// current attempts, so a re-arm while leased is caught by the attempts = 0
/// guard of [`lease::complete`]. `false` when the worker no longer holds
/// the task.
pub async fn complete_for_worker<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    worker_id: Uuid,
) -> Result<bool, DbErr> {
    match held(db, task_id, worker_id, " FOR UPDATE").await? {
        Some(task) => lease::complete(db, &task).await,
        None => Ok(false),
    }
}

/// Extend the lease of `task_id` if `worker_id` holds it (a heartbeat).
pub async fn renew_for_worker<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    worker_id: Uuid,
) -> Result<bool, DbErr> {
    match leased_to(db, task_id, worker_id).await? {
        Some(mut task) => lease::renew(db, &mut task).await,
        None => Ok(false),
    }
}

/// One unexpired lease a worker holds: the task and its kind.
#[derive(Debug, Clone, PartialEq, Eq, FromQueryResult)]
pub struct Lease {
    pub id: Uuid,
    pub kind: String,
}

/// The unexpired leases `worker_id` holds (its capacity in use). An expired
/// one — a task the worker dropped, e.g. after a lease-lost 404 — frees its
/// slot, so the claim that re-takes expired leases still runs.
pub async fn leased_by<C: ConnectionTrait>(db: &C, worker_id: Uuid) -> Result<Vec<Lease>, DbErr> {
    Lease::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT id, kind FROM task \
         WHERE worker_id = $1 AND status = 'leased' AND lease_until > now()",
        [worker_id.into()],
    ))
    .all(db)
    .await
}

/// Return every task `worker_id` holds to the queue at once (the worker
/// disconnected or was revoked). The claim's attempt stays counted: a task
/// that keeps killing workers is failed after [`MAX_ATTEMPTS`] instead of
/// looping forever; otherwise it is due again immediately (no backoff — the
/// task did not fail, its worker went away).
pub async fn release_worker<C: ConnectionTrait>(db: &C, worker_id: Uuid) -> Result<u64, DbErr> {
    let res = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE task SET \
                 status = CASE WHEN attempts >= $2 THEN 'failed' ELSE 'pending' END, \
                 last_error = CASE WHEN attempts >= $2 THEN 'worker disconnected' \
                     ELSE last_error END, \
                 lease_until = NULL, worker_id = NULL, next_attempt_at = now() \
             WHERE worker_id = $1 AND status = 'leased'",
            [worker_id.into(), MAX_ATTEMPTS.into()],
        ))
        .await?;
    Ok(res.rows_affected())
}

/// The worker kinds served by a worker seen within `grace` — those it
/// announced in its hello (`worker.ops`); a connected worker refreshes
/// `last_seen_at` every keepalive, well inside the (clamped) grace. A zero
/// grace never defers to workers.
pub async fn served_kinds<C: ConnectionTrait>(
    db: &C,
    grace: Duration,
) -> Result<Vec<String>, DbErr> {
    if grace.is_zero() {
        return Ok(Vec::new());
    }
    #[derive(FromQueryResult)]
    struct Kind {
        kind: String,
    }
    let rows = Kind::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT DISTINCT unnest(ops) AS kind FROM worker \
         WHERE last_seen_at > now() - make_interval(secs => $1::double precision)",
        [grace.as_secs_f64().into()],
    ))
    .all(db)
    .await?;
    Ok(rows.into_iter().map(|r| r.kind).collect())
}
