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
/// Face re-match of the active model's suggestions (ADR 0010 decision 6,
/// ADR 0020 decision 5); `hash` empty.
pub const KIND_FACE_REMATCH: &str = "face_rematch";
/// Unknown-face clustering (ADR 0020 decision 6); `hash` empty.
pub const KIND_FACE_CLUSTER: &str = "face_cluster";
/// Queue a model's `faces` tasks for every stored image; `hash` empty,
/// keyed by the model.
pub const KIND_FACE_BACKFILL: &str = "face_backfill";
/// Queue `analyze` for every stored image that has none (#121: a library
/// stored before the op existed); `hash` empty, queued once.
pub const KIND_ANALYZE_BACKFILL: &str = "analyze_backfill";
/// Queue `audio_meta` for every stored audio/video file that has none
/// (#99); `hash` empty, queued once.
pub const KIND_AUDIO_META_BACKFILL: &str = "audio_meta_backfill";
/// Queue `thumbnails` for every stored content of a type a worker newly
/// announced (#124, `job::thumbnail_types`); `hash` empty, keyed by the
/// type pattern.
pub const KIND_THUMBNAILS_BACKFILL: &str = "thumbnails_backfill";

/// Reverse-geocode one photo's EXIF coordinates (per content hash). Queued
/// whenever metadata with coordinates is stored; always core's (the API key
/// stays in core).
pub const KIND_GEOCODE: &str = "geocode";

/// WebP thumbnails of an image (#119). Worker-only: core's runner never
/// runs it, with no worker the task waits (ADR 0010 decision 4) and the
/// clients show a type icon.
pub const KIND_THUMBNAILS: &str = byteburrow_worker::api::KIND_THUMBNAILS;

/// Faces + embeddings of an image for one embedding model (#120, params key
/// `model_id/model_version`). Worker-only, assigned only to a worker that
/// announced the model.
pub const KIND_FACES: &str = byteburrow_worker::api::KIND_FACES;

/// Dominant colours + LLM keywords of an image (#121). Worker-only, queued
/// with `thumbnails` (the same image types).
pub const KIND_ANALYZE: &str = byteburrow_worker::api::KIND_ANALYZE;

/// Audio tags / video container probe of audio and video content (#99),
/// stored in `audio`/`video`. A worker kind with a core fallback, like
/// `metadata`.
pub const KIND_AUDIO_META: &str = byteburrow_worker::api::KIND_AUDIO_META;

/// The kinds core executes itself. `metadata` and `audio_meta` are also
/// worker kinds: the runner leaves them to workers while one serving them
/// is alive ([`claimable_core_kinds`]).
pub const CORE_KINDS: [&str; 10] = [
    KIND_HASH,
    KIND_METADATA,
    KIND_AUDIO_META,
    KIND_AUDIO_META_BACKFILL,
    KIND_THUMBNAILS_BACKFILL,
    KIND_FACE_REMATCH,
    KIND_FACE_CLUSTER,
    KIND_FACE_BACKFILL,
    KIND_ANALYZE_BACKFILL,
    KIND_GEOCODE,
];

/// The kinds a worker may be assigned (intersected with its `hello.ops`).
pub const WORKER_KINDS: [&str; 5] = [
    KIND_METADATA,
    KIND_THUMBNAILS,
    KIND_FACES,
    KIND_ANALYZE,
    KIND_AUDIO_META,
];

/// The kinds core's runner claims: all of [`CORE_KINDS`], minus the worker
/// kinds a live worker serves (`served` — [`served_kinds`]). A worker kind
/// outside [`CORE_KINDS`] (`thumbnails`, `faces`, `analyze`) is never among
/// them.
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

/// Queue the per-content processing for `hash`, of the detected
/// `content_type` (`storage::detect`), unless it already ran (or is
/// queued/running); a `failed` one is re-armed. `metadata` always (its run
/// skips non-images), the rest by type ([`enqueue_thumbnails`]). Call it in
/// the transaction that makes an entry reference `hash`: the hash lock
/// orders it against a concurrent garbage collection of the same content.
pub async fn enqueue_content<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    content_type: &str,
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
    enqueue_thumbnails(db, hash, content_type, OnExisting::RearmFailed).await?;
    Ok(())
}

/// Queue the per-type work for `hash` of the detected `content_type`:
/// `audio_meta` for audio and video ([`is_media`]); `thumbnails` when the
/// workers announced the type (`job::thumbnail_types`, #124 — audio: its
/// cover art); `analyze` and `faces` for every queued embedding model
/// (`face::queued_models`) when it is a raster image the worker decodes
/// ([`is_raster_image`]). `true` when `thumbnails` were queued. Like
/// [`enqueue_content`], call it in the transaction that references `hash`
/// — also when a rename re-detects the type of existing content.
///
/// [`is_raster_image`]: byteburrow_worker::api::is_raster_image
/// [`is_media`]: byteburrow_worker::api::is_media
pub async fn enqueue_thumbnails<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    content_type: &str,
    on_existing: OnExisting,
) -> Result<bool, DbErr> {
    use byteburrow_worker::api::{is_media, is_raster_image};
    let media = is_media(content_type);
    let raster = is_raster_image(content_type);
    let thumbnails = super::thumbnail_types::wanted(db, content_type).await?;
    if !(media || raster || thumbnails) {
        return Ok(false);
    }
    lock_hash(db, hash).await?;
    if media {
        enqueue(db, hash, KIND_AUDIO_META, json!({}), "", on_existing).await?;
    }
    if thumbnails {
        enqueue(db, hash, KIND_THUMBNAILS, json!({}), "", on_existing).await?;
    }
    if raster {
        enqueue(db, hash, KIND_ANALYZE, json!({}), "", on_existing).await?;
        for model in crate::face::queued_models() {
            enqueue_faces(db, hash, model, on_existing).await?;
        }
    }
    Ok(thumbnails)
}

/// Queue the one-off backfill `kind` (`analyze_backfill`,
/// `audio_meta_backfill`) — once: a done backfill stays done (new content is
/// queued as it arrives), a failed one starts over.
pub async fn enqueue_backfill<C: ConnectionTrait>(db: &C, kind: &str) -> Result<(), DbErr> {
    enqueue(db, &[], kind, json!({}), "", OnExisting::RearmFailed).await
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

mod faces;
mod lease;
mod worker;
pub use faces::{
    CLUSTER_DEBOUNCE_SECS, enqueue_face_backfill, enqueue_face_cluster, enqueue_face_rematch,
    enqueue_faces, faces_model, forget_face_backfills,
};
pub use lease::{claim, complete, fail, renew};
pub use worker::{
    Lease, claim_for_worker, complete_for_worker, leased_by, leased_to, release_worker,
    renew_for_worker, served_kinds,
};

#[cfg(test)]
mod tests;
