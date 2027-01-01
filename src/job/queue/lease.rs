//! Leases: claim due tasks, renew, complete and fail them — fenced on the
//! exact `lease_until` the holder got, so a holder whose lease expired and
//! was re-claimed can no longer record anything.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement, Value};
use uuid::Uuid;

use super::{LEASE_SECS, MAX_ATTEMPTS, backoff_secs};
use crate::entity::task;

/// Claim up to `max` due tasks of `kinds`: pending ones whose
/// `next_attempt_at` has passed and leased ones whose lease expired. Each
/// claim counts as an attempt; expired leases that already used up
/// [`MAX_ATTEMPTS`] are failed instead of re-claimed.
///
/// `ids` restricts both steps to those tasks — for tests and one-off tooling
/// ([`crate::job::run_tasks_until_settled`]) that share the queue with other
/// callers and must never claim (or fail) a task someone else watches. The
/// runner passes `None`.
pub async fn claim<C: ConnectionTrait>(
    db: &C,
    kinds: &[&str],
    ids: Option<&[Uuid]>,
    max: u64,
) -> Result<Vec<task::Model>, DbErr> {
    claim_as(db, kinds, ids, max, None, &[], None).await
}

/// Which `thumbnails` tasks a worker claims (#124), as `LIKE` patterns: one
/// whose content has a type it announced (`mine`), or one whose content no
/// announced type covers any more (`effective`: a rename re-typed it, its
/// renderer was revoked or lapsed) — the assignment then drops it
/// ([`discard`]) instead of leaving it to nobody.
pub(super) struct ThumbnailFilter {
    pub(super) mine: Vec<String>,
    pub(super) effective: Vec<String>,
}

/// [`claim`] for `worker` (`task.worker_id`; `None` = core's runner). A
/// `faces` task is claimed only when its model (params key) is among
/// `face_models` — the ones the worker announced —, a `thumbnails` task
/// only as `thumbnails` allows.
pub(super) async fn claim_as<C: ConnectionTrait>(
    db: &C,
    kinds: &[&str],
    ids: Option<&[Uuid]>,
    max: u64,
    worker: Option<Uuid>,
    face_models: &[String],
    thumbnails: Option<ThumbnailFilter>,
) -> Result<Vec<task::Model>, DbErr> {
    let (mine, effective) = match thumbnails {
        Some(f) => (Some(f.mine), Some(f.effective)),
        None => (None, None),
    };
    let ids = || Value::from(ids.map(<[Uuid]>::to_vec));
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE task SET status = 'failed', lease_until = NULL, \
         last_error = coalesce(last_error, 'lease expired') \
         WHERE status = 'leased' AND lease_until < now() AND attempts >= $1 \
           AND ($2::uuid[] IS NULL OR id = ANY($2))",
        [MAX_ATTEMPTS.into(), ids()],
    ))
    .await?;

    let kinds: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
    task::Model::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE task t SET status = 'leased', attempts = t.attempts + 1, worker_id = $5, \
             lease_until = now() + make_interval(secs => $3::double precision) \
         FROM (SELECT id FROM task \
               WHERE kind = ANY($1) AND ($4::uuid[] IS NULL OR id = ANY($4)) \
                 AND (kind <> $6 OR params_key = ANY($7)) \
                 AND (kind <> $8 OR $9::text[] IS NULL \
                      OR EXISTS (SELECT 1 FROM entry e \
                          WHERE e.hash = task.hash AND e.content_type LIKE ANY($9)) \
                      OR NOT EXISTS (SELECT 1 FROM entry e \
                          WHERE e.hash = task.hash AND e.content_type LIKE ANY($10))) \
                 AND ((status = 'pending' AND next_attempt_at <= now()) \
                      OR (status = 'leased' AND lease_until < now())) \
               ORDER BY next_attempt_at, id \
               LIMIT $2 \
               FOR UPDATE SKIP LOCKED) due \
         WHERE t.id = due.id \
         RETURNING t.*",
        [
            Value::from(kinds),
            (max as i64).into(),
            LEASE_SECS.into(),
            ids(),
            worker.into(),
            super::KIND_FACES.into(),
            Value::from(face_models.to_vec()),
            super::KIND_THUMBNAILS.into(),
            Value::from(mine),
            Value::from(effective),
        ],
    ))
    .all(db)
    .await
}

/// Mark a claimed task done — or `pending` again when it was re-armed while
/// running ([`super::OnExisting::Rearm`]). A re-arm shows as attempts that
/// differ from the claim's, or as attempts = 0 on a leased row (a claim
/// always leaves ≥ 1) — the latter also when `task` was re-read after the
/// re-arm, as the worker path does. A no-op returning `false` when the
/// lease was lost (expired and re-claimed).
pub async fn complete<C: ConnectionTrait>(db: &C, task: &task::Model) -> Result<bool, DbErr> {
    let res = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE task SET \
             status = CASE WHEN attempts = $3 AND attempts > 0 THEN 'done' ELSE 'pending' END, \
             next_attempt_at = CASE WHEN attempts = $3 AND attempts > 0 \
                 THEN next_attempt_at ELSE GREATEST(next_attempt_at, now()) END, \
             lease_until = NULL, last_error = NULL \
         WHERE id = $1 AND status = 'leased' AND lease_until = $2",
            [
                task.id.into(),
                task.lease_until.into(),
                task.attempts.into(),
            ],
        ))
        .await?;
    Ok(res.rows_affected() > 0)
}

/// Drop a claimed task instead of completing it — a `thumbnails` task of
/// content no worker renders (#124): with no row, the thumbnail backfill
/// queues it again once a type covers the content. A task re-armed while
/// claimed (see [`complete`]) is completed instead, so it runs again.
/// `false` when the lease was lost.
pub async fn discard<C: ConnectionTrait>(db: &C, task: &task::Model) -> Result<bool, DbErr> {
    let res = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM task WHERE id = $1 AND status = 'leased' AND lease_until = $2 \
               AND attempts = $3 AND attempts > 0",
            [
                task.id.into(),
                task.lease_until.into(),
                task.attempts.into(),
            ],
        ))
        .await?;
    match res.rows_affected() {
        0 => complete(db, task).await,
        _ => Ok(true),
    }
}

/// Record a failed attempt: back to `pending` after [`backoff_secs`] when
/// `retryable` and attempts remain, otherwise `failed`. A task re-armed
/// while running (see [`complete`]) is `pending` again at once (the failure
/// was on old input).
pub async fn fail<C: ConnectionTrait>(
    db: &C,
    task: &task::Model,
    error: &str,
    retryable: bool,
) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE task SET \
             status = CASE WHEN attempts <> $7 OR attempts = 0 OR ($3 AND attempts < $4) \
                 THEN 'pending' ELSE 'failed' END, \
             next_attempt_at = CASE WHEN attempts <> $7 OR attempts = 0 \
                 THEN GREATEST(next_attempt_at, now()) \
                 ELSE now() + make_interval(secs => $5::double precision) END, \
             lease_until = NULL, last_error = $2 \
         WHERE id = $1 AND status = 'leased' AND lease_until = $6",
        [
            task.id.into(),
            error.into(),
            retryable.into(),
            MAX_ATTEMPTS.into(),
            backoff_secs(task.attempts).into(),
            task.lease_until.into(),
            task.attempts.into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Extend a held lease by [`LEASE_SECS`] from now; on success `task` carries
/// the new `lease_until` (which [`complete`]/[`fail`] match on). Returns
/// `false` when the lease was lost meanwhile.
pub async fn renew<C: ConnectionTrait>(db: &C, task: &mut task::Model) -> Result<bool, DbErr> {
    #[derive(FromQueryResult)]
    struct Renewed {
        lease_until: Option<DateTime<Utc>>,
    }
    let renewed = Renewed::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE task SET lease_until = now() + make_interval(secs => $3::double precision) \
         WHERE id = $1 AND status = 'leased' AND lease_until = $2 \
         RETURNING lease_until",
        [task.id.into(), task.lease_until.into(), LEASE_SECS.into()],
    ))
    .one(db)
    .await?;
    Ok(match renewed {
        Some(r) => {
            task.lease_until = r.lease_until;
            true
        }
        None => false,
    })
}
