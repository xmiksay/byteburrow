use uuid::Uuid;
pub(crate) mod analyze;
pub(crate) mod audio_meta;
pub mod backfill;
mod exif_remote;
pub(crate) mod metadata;
pub mod queue;
mod runner;
pub mod thumbnail_types;

pub use runner::{RunnerHandle, TaskRunner};

use std::time::Duration;

use sea_orm::DatabaseConnection;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::entity::task;
use crate::storage::Storage;

/// How often a running task's lease is renewed — well inside
/// [`queue::LEASE_SECS`], so a long task (a re-match over a large pool,
/// hashing a big file on a slow disk) keeps its lease.
const HEARTBEAT: Duration = Duration::from_secs(queue::LEASE_SECS as u64 / 3);

/// Claim up to `max` due tasks of `kinds` (only `ids`, when given), run them
/// concurrently and record each outcome. Returns how many were claimed.
async fn run_batch(
    db: &DatabaseConnection,
    kinds: &[&str],
    ids: Option<&[Uuid]>,
    max: u64,
) -> anyhow::Result<usize> {
    let tasks = queue::claim(db, kinds, ids, max).await?;
    Ok(run_claimed(db, tasks).await)
}

async fn run_claimed(db: &DatabaseConnection, tasks: Vec<task::Model>) -> usize {
    let claimed = tasks.len();
    let runs = tasks.into_iter().map(|mut task| async move {
        let job = task.clone();
        // Only the work is guarded: a panic must not cancel an in-flight
        // lease renewal, or `task` would miss the lease the DB has and the
        // outcome could not be recorded.
        let outcome = execute_leased(db, &mut task, HEARTBEAT, guarded(execute(db, &job))).await;
        let recorded = match &outcome {
            Ok(()) => queue::complete(db, &task).await.map(|_| ()),
            Err(e) => {
                let retryable = is_transient(e);
                warn!(task_id = %task.id, kind = %task.kind, attempts = task.attempts,
                      retryable, error = %format!("{e:#}"), "Task failed");
                queue::fail(db, &task, &format!("{e:#}"), retryable).await
            }
        };
        if let Err(e) = recorded {
            // The lease expires and the task is claimed again.
            error!(task_id = %task.id, error = %e, "Task outcome not recorded");
        }
    });
    futures_util::future::join_all(runs).await;
    claimed
}

/// Turn a panic inside a task into a (permanent) error, so it neither
/// kills the runner's runtime nor leaves the task leased until expiry.
async fn guarded<F>(task: F) -> anyhow::Result<()>
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    use futures_util::FutureExt;
    match std::panic::AssertUnwindSafe(task).catch_unwind().await {
        Ok(outcome) => outcome,
        Err(panic) => Err(anyhow::anyhow!("task panicked: {}", panic_message(&*panic))),
    }
}

/// The message of a caught panic.
fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".into())
}

/// Run the core tasks `ids` while any of them is due (tests and one-off
/// tooling; a retry scheduled in the future is not waited for). Scoped to
/// `ids` so concurrent callers sharing the queue never claim each other's
/// tasks.
pub async fn run_tasks_until_settled(
    db: &DatabaseConnection,
    ids: &[Uuid],
) -> anyhow::Result<usize> {
    let mut total = 0;
    loop {
        let tasks = queue::claim(db, &queue::CORE_KINDS, Some(ids), 8).await?;
        let n = run_claimed(db, tasks).await;
        if n == 0 {
            return Ok(total);
        }
        total += n;
    }
}

/// Run `work` (the task's [`execute`]) while renewing its lease every `heartbeat`; `task`
/// ends up carrying the current lease for [`queue::complete`]/[`queue::fail`].
/// The heartbeat runs beside the task (`join!`), so a renewal waiting for a
/// pool connection never pauses the task; once the task is done an in-flight
/// renewal still finishes, so `task` holds the lease the DB has.
async fn execute_leased(
    db: &DatabaseConnection,
    task: &mut task::Model,
    heartbeat: Duration,
    work: impl std::future::Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    let done = tokio::sync::Notify::new();
    let run = async {
        let outcome = work.await;
        done.notify_one();
        outcome
    };
    let renew = async {
        let mut beat = tokio::time::interval_at(tokio::time::Instant::now() + heartbeat, heartbeat);
        loop {
            tokio::select! {
                biased;
                _ = done.notified() => return,
                _ = beat.tick() => {}
            }
            match queue::renew(db, task).await {
                Ok(true) => {}
                // Another claimer holds it now; finishing is harmless (the
                // outcome is not recorded), the work is idempotent.
                Ok(false) => warn!(task_id = %task.id, "Task lease lost while running"),
                Err(e) => warn!(task_id = %task.id, error = %e, "Renewing a task lease failed"),
            }
        }
    };
    tokio::join!(run, renew).0
}

async fn execute(db: &DatabaseConnection, task: &task::Model) -> anyhow::Result<()> {
    match task.kind.as_str() {
        queue::KIND_HASH => {
            let entry_id = task
                .params
                .get("entry_id")
                .and_then(|v| v.as_str())
                .and_then(|v| Uuid::parse_str(v).ok())
                .ok_or_else(|| anyhow::anyhow!("hash task without entry_id"))?;
            Storage::rehash_entry(db, entry_id).await?;
        }
        queue::KIND_METADATA => metadata::extract_metadata(db, &task.hash).await?,
        queue::KIND_AUDIO_META => audio_meta::run(db, &task.hash).await?,
        queue::KIND_GEOCODE => {
            // Best effort: a provider outage must never fail the task (the
            // lookup memoizes failures itself).
            if let Err(e) = crate::geo::resolve_photo_place(db, &task.hash, &Config::get()).await {
                warn!(error = %e, "photo location resolution skipped");
            }
        }
        queue::KIND_FACE_REMATCH => {
            let faces = &Config::get().face;
            let outcome =
                crate::face::matching::rematch(db, &faces.active, faces.params, crate::face::BATCH)
                    .await?;
            info!(%outcome, "Face re-match task complete");
        }
        queue::KIND_FACE_CLUSTER => {
            let faces = &Config::get().face;
            let outcome = crate::face::cluster::cluster(
                db,
                &faces.active,
                faces.params.threshold,
                crate::face::BATCH,
            )
            .await?;
            info!(%outcome, "Face clustering task complete");
        }
        queue::KIND_ANALYZE_BACKFILL => {
            let visited = analyze::backfill(db).await?;
            info!(visited, "Analyze task backfill complete");
        }
        queue::KIND_THUMBNAILS_BACKFILL => {
            let visited = thumbnail_types::backfill(db, &task.params_key).await?;
            info!(pass = %task.params_key, visited, "Thumbnail backfill complete");
        }
        queue::KIND_AUDIO_META_BACKFILL => {
            let visited = audio_meta::backfill(db).await?;
            info!(visited, "Audio/video metadata backfill complete");
        }
        queue::KIND_FACE_BACKFILL => {
            let model = queue::faces_model(&task.params_key)
                .ok_or_else(|| anyhow::anyhow!("face backfill of an unknown model"))?;
            let visited = crate::face::backfill::enqueue_all(db, &model).await?;
            info!(model = %model.key(), visited, "Face task backfill complete");
        }
        other => anyhow::bail!("unknown task kind {other}"),
    }
    Ok(())
}

/// Decide whether a failed task is worth retrying.
///
/// Walks the whole `anyhow` error *chain* (context layers wrap the real
/// cause) and defaults to **permanent** — retrying a logic bug only burns
/// attempts:
///
/// - **Transient**: `sea_orm::DbErr` (pool timeouts, dropped connections)
///   except `RecordNotFound` (a missing storage/entry row will not heal),
///   and `std::io::Error` except `NotFound`/`IsADirectory` (file vanished
///   or was replaced by a directory — expected churn, not a fault).
/// - **Permanent**: `RecordNotFound`, vanished-file io errors, and anything
///   unrecognized (logic errors, malformed input, …).
pub(crate) fn is_transient(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(db_err) = cause.downcast_ref::<sea_orm::DbErr>() {
            return !matches!(db_err, sea_orm::DbErr::RecordNotFound(_));
        }
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            return !matches!(
                io_err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::IsADirectory
            );
        }
    }
    false
}

#[cfg(test)]
mod tests;
