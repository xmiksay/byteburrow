//! The queue as a connected worker sees it (#118): leases recorded with the
//! worker that holds them (`task.worker_id`), so its data requests and
//! messages reach only its own tasks, and released at once when it
//! disconnects.

use std::time::Duration;

use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement};
use uuid::Uuid;

use super::{MAX_ATTEMPTS, lease};
use crate::entity::task;

/// Claim up to `max` due tasks of `kinds` for `worker_id`.
pub async fn claim_for_worker<C: ConnectionTrait>(
    db: &C,
    kinds: &[&str],
    worker_id: Uuid,
    max: u64,
) -> Result<Vec<task::Model>, DbErr> {
    lease::claim_as(db, kinds, None, max, Some(worker_id)).await
}

/// The task `task_id` if `worker_id` holds its unexpired lease.
pub async fn leased_to<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    worker_id: Uuid,
) -> Result<Option<task::Model>, DbErr> {
    task::Model::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT * FROM task WHERE id = $1 AND worker_id = $2 \
           AND status = 'leased' AND lease_until > now()",
        [task_id.into(), worker_id.into()],
    ))
    .one(db)
    .await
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

/// How many tasks `worker_id` holds right now (its capacity in use).
pub async fn count_leased<C: ConnectionTrait>(db: &C, worker_id: Uuid) -> Result<u64, DbErr> {
    #[derive(FromQueryResult)]
    struct Count {
        n: i64,
    }
    let row = Count::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT count(*) AS n FROM task WHERE worker_id = $1 AND status = 'leased'",
        [worker_id.into()],
    ))
    .one(db)
    .await?;
    Ok(row.map_or(0, |r| r.n.max(0) as u64))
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

/// Whether any worker was seen within `grace` (connected workers refresh
/// `last_seen_at` well inside any sensible grace). A zero grace never
/// defers to workers.
pub async fn workers_alive<C: ConnectionTrait>(db: &C, grace: Duration) -> Result<bool, DbErr> {
    if grace.is_zero() {
        return Ok(false);
    }
    #[derive(FromQueryResult)]
    struct Alive {
        alive: bool,
    }
    let row = Alive::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT EXISTS (SELECT 1 FROM worker \
             WHERE last_seen_at > now() - make_interval(secs => $1::double precision)) AS alive",
        [grace.as_secs_f64().into()],
    ))
    .one(db)
    .await?;
    Ok(row.is_some_and(|r| r.alive))
}
