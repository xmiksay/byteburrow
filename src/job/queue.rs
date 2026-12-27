//! Durable task queue with leases (ADR 0010 decisions 2, 6, 9; ADR 0011
//! decision 5).
//!
//! A task is unique per `(hash, kind, params_key)` and its row is also the
//! completion record: enqueueing content that already has a `done` task of
//! that kind is a no-op, so an unchanged re-scan costs nothing. Core's runner
//! claims due tasks exactly like the future worker will — `FOR UPDATE SKIP
//! LOCKED` plus a lease; an expired lease puts the task back in the queue, a
//! failure schedules a retry with exponential backoff, and after
//! [`MAX_ATTEMPTS`] the task stays `failed`.

use std::sync::LazyLock;
use std::time::Duration;

use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement, Value};
use serde_json::json;
use tokio::sync::Notify;

use crate::entity::task;

/// Re-hash one entry whose file changed outside ByteBurrow (`params.entry_id`;
/// `hash` empty). Keyed by entry id, so a pending re-hash survives renames.
pub const KIND_HASH: &str = "hash";
/// EXIF + reverse geocoding for one piece of content.
pub const KIND_METADATA: &str = "metadata";
/// Face re-match backfill (ADR 0010 decision 6); `hash` empty, params carry
/// the optional embedding-model scope.
pub const KIND_FACE_REMATCH: &str = "face_rematch";

/// The kinds core executes itself (worker kinds arrive with #94).
pub const CORE_KINDS: [&str; 3] = [KIND_HASH, KIND_METADATA, KIND_FACE_REMATCH];

/// Attempts (claims) a task gets before it is left `failed`.
pub const MAX_ATTEMPTS: i32 = 5;
/// How long a claim holds a task before it returns to the queue.
pub const LEASE_SECS: i64 = 600;
const BACKOFF_BASE_SECS: i64 = 30;
const BACKOFF_CAP_SECS: i64 = 3600;

static WAKE: LazyLock<Notify> = LazyLock::new(Notify::new);

/// Nudge the runner after a committed enqueue (it also polls periodically).
pub fn wake() {
    WAKE.notify_one();
}

/// Wait for [`wake`] or `max`, whichever comes first.
pub async fn wait_for_work(max: Duration) {
    let _ = tokio::time::timeout(max, WAKE.notified()).await;
}

/// Delay before the next attempt after the `attempts`-th failed one:
/// 30 s, 60 s, 120 s, … capped at one hour.
pub fn backoff_secs(attempts: i32) -> i64 {
    let exp = attempts.saturating_sub(1).clamp(0, 20) as u32;
    BACKOFF_BASE_SECS
        .saturating_mul(1_i64 << exp)
        .min(BACKOFF_CAP_SECS)
}

/// What to do when the task already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnExisting {
    /// Keep it as is — a `done` task stays done (per-content processing).
    Keep,
    /// Reset it to a fresh pending task (the work must run again).
    Rearm,
}

/// Insert a task; see [`OnExisting`] for the conflict policy.
pub async fn enqueue<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    kind: &str,
    params: serde_json::Value,
    params_key: &str,
    on_existing: OnExisting,
) -> Result<(), DbErr> {
    let conflict = match on_existing {
        OnExisting::Keep => "DO NOTHING",
        OnExisting::Rearm => {
            "DO UPDATE SET params = EXCLUDED.params, status = 'pending', attempts = 0, \
             next_attempt_at = now(), lease_until = NULL, last_error = NULL"
        }
    };
    let sql = format!(
        "INSERT INTO task (hash, kind, params, params_key) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (hash, kind, params_key) {conflict}"
    );
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [
            hash.to_vec().into(),
            kind.into(),
            params.into(),
            params_key.into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Queue a re-hash of entry `entry_id` (file changed outside ByteBurrow).
pub async fn enqueue_rehash<C: ConnectionTrait>(db: &C, entry_id: i32) -> Result<(), DbErr> {
    enqueue(
        db,
        &[],
        KIND_HASH,
        json!({ "entry_id": entry_id }),
        &entry_id.to_string(),
        OnExisting::Rearm,
    )
    .await
}

/// Queue the per-content processing for `hash` unless it already ran. Call
/// it in the transaction that makes an entry reference `hash`: the hash lock
/// orders it against a concurrent garbage collection of the same content.
pub async fn enqueue_content<C: ConnectionTrait>(db: &C, hash: &[u8]) -> Result<(), DbErr> {
    lock_hash(db, hash).await?;
    enqueue(db, hash, KIND_METADATA, json!({}), "", OnExisting::Keep).await
}

/// Transaction-scoped advisory lock on one content hash. Garbage collection
/// takes it before deciding a hash is unreferenced, a writer before
/// enqueueing the hash's processing — so a GC never deletes the completion
/// record of content a concurrent upload is just adding.
pub async fn lock_hash<C: ConnectionTrait>(db: &C, hash: &[u8]) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_advisory_xact_lock(hashtextextended(encode($1, 'hex'), 0))",
        [hash.to_vec().into()],
    ))
    .await?;
    Ok(())
}

/// Queue a face re-match, optionally scoped to one embedding model.
pub async fn enqueue_face_rematch<C: ConnectionTrait>(
    db: &C,
    scope: Option<(String, String)>,
) -> Result<(), DbErr> {
    let (params, key) = match scope {
        Some((model_id, model_version)) => {
            let key = format!("{model_id}/{model_version}");
            (
                json!({ "model_id": model_id, "model_version": model_version }),
                key,
            )
        }
        None => (json!({}), "*".to_string()),
    };
    enqueue(db, &[], KIND_FACE_REMATCH, params, &key, OnExisting::Rearm).await
}

/// The embedding-model scope stored by [`enqueue_face_rematch`].
pub fn rematch_scope(params: &serde_json::Value) -> Option<(String, String)> {
    let model_id = params.get("model_id")?.as_str()?;
    let model_version = params.get("model_version")?.as_str()?;
    Some((model_id.to_string(), model_version.to_string()))
}

/// Claim up to `max` due tasks of `kinds`: pending ones whose
/// `next_attempt_at` has passed and leased ones whose lease expired. Each
/// claim counts as an attempt; expired leases that already used up
/// [`MAX_ATTEMPTS`] are failed instead of re-claimed.
pub async fn claim<C: ConnectionTrait>(
    db: &C,
    kinds: &[&str],
    max: u64,
) -> Result<Vec<task::Model>, DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE task SET status = 'failed', lease_until = NULL, \
         last_error = coalesce(last_error, 'lease expired') \
         WHERE status = 'leased' AND lease_until < now() AND attempts >= $1",
        [MAX_ATTEMPTS.into()],
    ))
    .await?;

    let kinds: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
    task::Model::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE task t SET status = 'leased', attempts = t.attempts + 1, \
             lease_until = now() + make_interval(secs => $3::double precision) \
         FROM (SELECT id FROM task \
               WHERE kind = ANY($1) \
                 AND ((status = 'pending' AND next_attempt_at <= now()) \
                      OR (status = 'leased' AND lease_until < now())) \
               ORDER BY next_attempt_at, id \
               LIMIT $2 \
               FOR UPDATE SKIP LOCKED) due \
         WHERE t.id = due.id \
         RETURNING t.*",
        [Value::from(kinds), (max as i64).into(), LEASE_SECS.into()],
    ))
    .all(db)
    .await
}

/// Mark a claimed task done. A no-op when the lease was lost (expired and
/// re-claimed) or the task was re-armed meanwhile — it then runs again.
pub async fn complete<C: ConnectionTrait>(db: &C, task: &task::Model) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE task SET status = 'done', lease_until = NULL, last_error = NULL \
         WHERE id = $1 AND status = 'leased' AND lease_until = $2",
        [task.id.into(), task.lease_until.into()],
    ))
    .await?;
    Ok(())
}

/// Record a failed attempt: back to `pending` after [`backoff_secs`] when
/// `retryable` and attempts remain, otherwise `failed`.
pub async fn fail<C: ConnectionTrait>(
    db: &C,
    task: &task::Model,
    error: &str,
    retryable: bool,
) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE task SET \
             status = CASE WHEN $3 AND attempts < $4 THEN 'pending' ELSE 'failed' END, \
             next_attempt_at = now() + make_interval(secs => $5::double precision), \
             lease_until = NULL, last_error = $2 \
         WHERE id = $1 AND status = 'leased' AND lease_until = $6",
        [
            task.id.into(),
            error.into(),
            retryable.into(),
            MAX_ATTEMPTS.into(),
            backoff_secs(task.attempts).into(),
            task.lease_until.into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Delete every task of the given content hashes (GC, ADR 0011 decision 6).
pub async fn delete_for_hashes<C: ConnectionTrait>(
    db: &C,
    hashes: &[Vec<u8>],
) -> Result<(), DbErr> {
    if hashes.is_empty() {
        return Ok(());
    }
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM task WHERE hash = ANY($1)",
        [Value::from(hashes.to_vec())],
    ))
    .await?;
    Ok(())
}

/// Delete the `hash` tasks of deleted entries (keyed by entry id, not by
/// content, so [`delete_for_hashes`] does not reach them).
pub async fn delete_rehash_tasks<C: ConnectionTrait>(
    db: &C,
    entry_ids: &[i32],
) -> Result<(), DbErr> {
    if entry_ids.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = entry_ids.iter().map(i32::to_string).collect();
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM task WHERE kind = $1 AND params_key = ANY($2)",
        [KIND_HASH.into(), Value::from(keys)],
    ))
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_from_thirty_seconds_and_caps_at_an_hour() {
        assert_eq!(backoff_secs(1), 30);
        assert_eq!(backoff_secs(2), 60);
        assert_eq!(backoff_secs(3), 120);
        assert_eq!(backoff_secs(8), 3600);
        assert_eq!(backoff_secs(i32::MAX), 3600);
        // Defensive: a zero/negative count never yields less than the base.
        assert_eq!(backoff_secs(0), 30);
        assert_eq!(backoff_secs(-4), 30);
    }

    #[test]
    fn rematch_scope_round_trips_params() {
        let params = json!({ "model_id": "arcface", "model_version": "1" });
        assert_eq!(
            rematch_scope(&params),
            Some(("arcface".to_string(), "1".to_string()))
        );
        assert_eq!(rematch_scope(&json!({})), None);
    }
}
