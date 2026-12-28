//! Durable task queue with leases (ADR 0010 decisions 2, 6, 9; ADR 0011
//! decision 5).
//!
//! A task is unique per `(hash, kind, params_key)` and its row is also the
//! completion record: enqueueing content that already has a `done` task of
//! that kind is a no-op, so an unchanged re-scan costs nothing. Core's runner
//! and the worker connections claim due tasks the same way (`lease.rs`,
//! `worker.rs`) — `FOR UPDATE SKIP LOCKED` plus a lease; an expired lease puts the task back in the queue, a
//! failure schedules a retry with exponential backoff, and after
//! [`MAX_ATTEMPTS`] the task stays `failed`. A running task's holder renews
//! its lease ([`renew`]), so only a dead holder's lease expires.

use std::sync::LazyLock;
use std::time::Duration;
use uuid::Uuid;

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use serde_json::json;
use tokio::sync::watch;

/// Re-hash one entry whose file changed outside ByteBurrow (`params.entry_id`;
/// `hash` empty). Keyed by entry id, so a pending re-hash survives renames.
pub const KIND_HASH: &str = "hash";
/// EXIF + reverse geocoding for one piece of content.
pub const KIND_METADATA: &str = "metadata";
/// Face re-match backfill (ADR 0010 decision 6); `hash` empty, params carry
/// the optional embedding-model scope.
pub const KIND_FACE_REMATCH: &str = "face_rematch";

/// Reverse-geocode one photo's EXIF coordinates (per content hash). Queued
/// whenever metadata with coordinates is stored; always core's (the API key
/// stays in core).
pub const KIND_GEOCODE: &str = "geocode";

/// WebP thumbnails of an image (#119). Worker-only: core's runner never
/// runs it, with no worker the task waits (ADR 0010 decision 4) and the
/// clients show a type icon.
pub const KIND_THUMBNAILS: &str = byteburrow_worker::api::KIND_THUMBNAILS;

/// The kinds core executes itself. `metadata` is also a worker kind: the
/// runner leaves it to workers while one serving it is alive
/// ([`claimable_core_kinds`]).
pub const CORE_KINDS: [&str; 4] = [KIND_HASH, KIND_METADATA, KIND_FACE_REMATCH, KIND_GEOCODE];

/// The kinds a worker may be assigned (intersected with its `hello.ops`).
pub const WORKER_KINDS: [&str; 2] = [KIND_METADATA, KIND_THUMBNAILS];

/// The kinds core's runner claims: all of [`CORE_KINDS`], minus the worker
/// kinds a live worker serves (`served` — [`served_kinds`]). A worker kind
/// outside [`CORE_KINDS`] (`thumbnails`) is never among them.
pub fn claimable_core_kinds(served: &[String]) -> Vec<&'static str> {
    CORE_KINDS
        .into_iter()
        .filter(|kind| !WORKER_KINDS.contains(kind) || !served.iter().any(|s| s == kind))
        .collect()
}

/// Attempts (claims) a task gets before it is left `failed`.
pub const MAX_ATTEMPTS: i32 = 5;
/// How long a claim (or its last [`renew`]al) holds a task before it
/// returns to the queue.
pub const LEASE_SECS: i64 = 600;
const BACKOFF_BASE_SECS: i64 = 30;
const BACKOFF_CAP_SECS: i64 = 3600;

/// A counter every [`wake`] bumps. A `watch` rather than a `Notify`: the
/// runner and every connected worker wait on it, each through its own
/// receiver, so no waiter misses a wake that happened while it was busy.
static WAKE: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);

/// Nudge the runner and the worker connections after a committed enqueue
/// (they also poll periodically).
pub fn wake() {
    WAKE.send_modify(|n| *n = n.wrapping_add(1));
}

/// A receiver for [`wait_for_work`]; keep it across waits.
pub fn subscribe() -> watch::Receiver<u64> {
    WAKE.subscribe()
}

/// Wait for a [`wake`] since `rx` last saw one, or `max`, whichever comes
/// first.
pub async fn wait_for_work(rx: &mut watch::Receiver<u64>, max: Duration) {
    let _ = tokio::time::timeout(max, rx.changed()).await;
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
    /// Keep it as is — a `done` task stays done.
    Keep,
    /// Reset it to a fresh pending task (the work must run again). A task
    /// that is running (`leased`) stays leased — a second claimer must not
    /// run it at the same time — but is marked for a re-run: its attempts
    /// drop to 0, so [`complete`] (whose claim counted ≥ 1) puts it back to
    /// `pending` instead of `done`.
    Rearm,
    /// [`Self::Rearm`] only when the params differ (the input changed since
    /// the task was queued) or the task is `done`. A pending or leased task
    /// for the same input is left alone, and a `failed` one stays failed, so
    /// repeated scans neither reset the attempts cap nor re-arm a running
    /// task.
    RearmIfChanged,
    /// [`Self::Keep`], except that a `failed` task starts over: a new
    /// reference to the content gives processing that gave up another go.
    RearmFailed,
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
    const REARM: &str = "DO UPDATE SET params = EXCLUDED.params, attempts = 0, \
         next_attempt_at = now(), last_error = NULL, \
         status = CASE WHEN task.status = 'leased' THEN 'leased' ELSE 'pending' END, \
         lease_until = CASE WHEN task.status = 'leased' THEN task.lease_until END";
    let conflict = match on_existing {
        OnExisting::Keep => "DO NOTHING".to_string(),
        OnExisting::Rearm => REARM.to_string(),
        OnExisting::RearmIfChanged => format!(
            "{REARM} WHERE task.status = 'done' OR task.params IS DISTINCT FROM EXCLUDED.params"
        ),
        OnExisting::RearmFailed => format!("{REARM} WHERE task.status = 'failed'"),
    };
    let sql = format!(
        "INSERT INTO task (id, hash, kind, params, params_key) VALUES ($5, $1, $2, $3, $4) \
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
            crate::entity::new_id().into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Queue a re-hash of entry `entry_id` (file changed outside ByteBurrow),
/// whose file on disk has `size` and `modified_at`. The stat is part of the
/// params, so with [`OnExisting::RearmIfChanged`] a re-scan of the same
/// unhashed file keeps the queued (or failed) task instead of resetting it.
pub async fn enqueue_rehash<C: ConnectionTrait>(
    db: &C,
    entry_id: Uuid,
    size: u64,
    modified_at: DateTime<Utc>,
    on_existing: OnExisting,
) -> Result<(), DbErr> {
    enqueue(
        db,
        &[],
        KIND_HASH,
        rehash_params(entry_id, size, modified_at),
        &entry_id.to_string(),
        on_existing,
    )
    .await
}

fn rehash_params(entry_id: Uuid, size: u64, modified_at: DateTime<Utc>) -> serde_json::Value {
    json!({ "entry_id": entry_id, "size": size, "mtime": modified_at.timestamp_micros() })
}

/// Queue the per-content processing for `hash`, now referenced at `path`,
/// unless it already ran (or is queued/running); a `failed` one is
/// re-armed. `metadata` always (its run skips non-images), `thumbnails`
/// only when [`wants_thumbnails`] holds for `path` and `header` (the
/// content's leading bytes, empty when not at hand). Call it in the transaction that makes an entry reference
/// `hash`: the hash lock orders it against a concurrent garbage collection
/// of the same content.
pub async fn enqueue_content<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    path: &str,
    header: &[u8],
) -> Result<(), DbErr> {
    lock_hash(db, hash).await?;
    enqueue(
        db,
        hash,
        KIND_METADATA,
        json!({}),
        "",
        OnExisting::RearmFailed,
    )
    .await?;
    enqueue_thumbnails(db, hash, path, header, OnExisting::RearmFailed).await?;
    Ok(())
}

/// Queue `thumbnails` for `hash`, now referenced at `path` (`header`: its
/// leading bytes, if read), when [`wants_thumbnails`] holds (`true` when
/// it does). Like
/// [`enqueue_content`], call it in the transaction that references `hash`
/// — also when a rename gives existing content an image name.
pub async fn enqueue_thumbnails<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    path: &str,
    header: &[u8],
    on_existing: OnExisting,
) -> Result<bool, DbErr> {
    if !wants_thumbnails(path, header) {
        return Ok(false);
    }
    lock_hash(db, hash).await?;
    enqueue(db, hash, KIND_THUMBNAILS, json!({}), "", on_existing).await?;
    Ok(true)
}

/// Whether content stored at `path` gets a `thumbnails` task: its
/// extension or the magic bytes of its leading `header` (empty when not at
/// hand, e.g. on a rename) name a type the worker renders — a misnamed or
/// extension-less image qualifies. A name naming an image type the worker
/// does not render ([`name_vetoes_thumbnails`]) wins over the bytes. The
/// worker's assignment re-checks the bytes, so a non-image with an image
/// name is settled without rendering.
pub fn wants_thumbnails(path: &str, header: &[u8]) -> bool {
    use byteburrow_worker::api::is_thumbnailable;
    let by_name = crate::storage::name_content_type(std::path::Path::new(path));
    !name_vetoes_thumbnails(path)
        && (by_name.is_some_and(is_thumbnailable)
            || is_thumbnailable(crate::storage::sniff_content_type(header)))
}

/// Whether `path`'s extension names an image type outside the thumbnailable
/// set (HEIC, camera RAW, SVG, …). Such a name decides: camera RAW files
/// start with a TIFF header, so their bytes would pass for a TIFF.
pub fn name_vetoes_thumbnails(path: &str) -> bool {
    crate::storage::name_content_type(std::path::Path::new(path))
        .is_some_and(|t| t.starts_with("image/") && !byteburrow_worker::api::is_thumbnailable(t))
}

/// [`lock_hash`] every hash a transaction is about to touch, once each and in
/// sorted order. A transaction that locks more than one hash must take them
/// all through this first (re-locking a held one later is free): two writers
/// swapping contents A and B would otherwise deadlock.
pub async fn lock_hashes<C: ConnectionTrait>(db: &C, hashes: &[&[u8]]) -> Result<(), DbErr> {
    let mut sorted = hashes.to_vec();
    sorted.sort();
    sorted.dedup();
    for hash in sorted {
        lock_hash(db, hash).await?;
    }
    Ok(())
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
/// content, so [`delete_for_hashes`] does not reach them). They always have
/// an empty `hash`, which lets the delete use the `(hash, kind, params_key)`
/// unique index.
pub async fn delete_rehash_tasks<C: ConnectionTrait>(
    db: &C,
    entry_ids: &[Uuid],
) -> Result<(), DbErr> {
    if entry_ids.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = entry_ids.iter().map(Uuid::to_string).collect();
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM task WHERE hash = ''::bytea AND kind = $1 AND params_key = ANY($2)",
        [KIND_HASH.into(), Value::from(keys)],
    ))
    .await?;
    Ok(())
}

/// Queue reverse geocoding of `hash`'s photo coordinates (re-armed: new
/// coordinates must be looked up again; a photo that already has a place is
/// a no-op for the task).
pub async fn enqueue_geocode<C: ConnectionTrait>(db: &C, hash: &[u8]) -> Result<(), DbErr> {
    enqueue(db, hash, KIND_GEOCODE, json!({}), "", OnExisting::Rearm).await
}

mod lease;
mod worker;
pub use lease::{claim, complete, fail, renew};
pub use worker::{
    claim_for_worker, complete_for_worker, count_leased, leased_to, release_worker,
    renew_for_worker, served_kinds,
};

#[cfg(test)]
mod tests;
