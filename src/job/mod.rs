mod exif;
mod face;
mod metadata;
pub mod queue;

// Re-exported for the face-management API (`src/web/face.rs`) and the CLI
// (`src/cli/face.rs`): the confirm/assign endpoints sync per-file
// meta after every label change, and the CLI `face match`/`face rematch`
// commands share the exact same code paths as the queued re-match task.
pub use face::{RematchOutcome, RematchScope, rematch_unconfirmed_faces, sync_face_meta};

use std::time::Duration;

use anyhow::Context;

use sea_orm::DatabaseConnection;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::entity::task;
use crate::storage::Storage;

/// Default nice value for background job threads (lower priority than web server).
/// Range: 0 (normal) to 19 (lowest priority). 10 is a reasonable background level.
const JOB_THREAD_NICE: i32 = 10;

/// How often an idle runner polls the queue when nobody wakes it (retries
/// that became due, tasks enqueued by another process).
const IDLE_POLL: Duration = Duration::from_secs(5);

/// How often a running task's lease is renewed — well inside
/// [`queue::LEASE_SECS`], so a long task (a re-match over a large pool,
/// hashing a big file on a slow disk) keeps its lease.
const HEARTBEAT: Duration = Duration::from_secs(queue::LEASE_SECS as u64 / 3);

/// Executes core's own task kinds from the durable queue (`queue`), on a
/// dedicated low-priority **current-thread** runtime on its own OS thread
/// ([`TaskRunner::spawn`]), so it never competes with the web runtime's
/// workers beyond that one (`nice`d) thread. With `concurrency > 1` the
/// claimed tasks run concurrently on it (they are I/O-bound; CPU-heavy
/// steps such as EXIF parsing are in `spawn_blocking`, long loops yield).
///
/// Coupling to the web runtime (accepted with the one-pool decision, ADR
/// 0012): the pool is shared, and a connection the runner opened stays
/// registered with *this* runtime's I/O driver, so web queries that later
/// reuse it are woken only when this (`nice`d) thread polls its driver.
/// Hence no task may run long without an `.await` that yields, and a task
/// panic is caught ([`guarded`]) so the runtime — and the connections it
/// drives — never goes down with it. It claims tasks exactly as an
/// external worker will (lease + `SKIP LOCKED`), so nothing is lost on
/// restart: an interrupted task's lease expires and it is claimed again.
pub struct TaskRunner {
    db: DatabaseConnection,
    concurrency: u64,
}

impl TaskRunner {
    pub fn new(db: DatabaseConnection, concurrency: usize) -> Self {
        let concurrency = concurrency.max(1);
        info!(
            concurrency,
            nice = JOB_THREAD_NICE,
            "Task runner concurrency"
        );
        Self {
            db,
            concurrency: concurrency as u64,
        }
    }

    /// Start the runner on its own OS thread and return once its runtime is
    /// up. The runtime is built *on* that thread, so a failed thread spawn
    /// never drops a runtime inside the caller's async context (which would
    /// panic instead of returning the error).
    pub async fn spawn(self) -> anyhow::Result<()> {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("job-runner".into())
            .spawn(move || {
                lower_priority();
                match runtime() {
                    Ok(runtime) => {
                        let _ = ready_tx.send(Ok(()));
                        self.run(runtime);
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })
            .context("failed to spawn the job runner thread")?;
        ready_rx
            .await
            .context("the job runner thread exited during startup")?
    }

    /// Run the claim loop forever on `runtime` (blocks the calling thread,
    /// which is the runner's own).
    fn run(self, runtime: tokio::runtime::Runtime) {
        let Self { db, concurrency } = self;
        runtime.block_on(async move {
            info!("Task runner started");
            loop {
                match run_batch(&db, concurrency).await {
                    Ok(0) => queue::wait_for_work(IDLE_POLL).await,
                    Ok(_) => {}
                    Err(e) => {
                        error!(error = %e, "Task runner: claiming failed");
                        tokio::time::sleep(IDLE_POLL).await;
                    }
                }
            }
        });
    }
}

/// The runner's current-thread runtime.
fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .thread_name("byteburrow-job")
        // Blocking-pool threads (`spawn_blocking`) get the same absolute
        // priority; the runtime's own thread is lowered in `spawn`.
        .on_thread_start(lower_priority)
        .enable_all()
        .build()
        .context("failed to create the task runner runtime")
}

/// Set the calling thread's nice value to [`JOB_THREAD_NICE`] so the web
/// server (normal priority) is always preferred. Absolute, not `nice()`'s
/// increment: threads inherit their creator's nice value, so blocking-pool
/// threads spawned from the (already lowered) runner thread would otherwise
/// end up at 19. On Linux `PRIO_PROCESS` with a thread id applies to that
/// thread only. Failure only costs priority, so it is logged, not fatal.
fn lower_priority() {
    // SAFETY: `gettid` and `setpriority` have no memory-safety preconditions.
    let rc = unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS as _, tid, JOB_THREAD_NICE)
    };
    if rc == -1 {
        let err = std::io::Error::last_os_error();
        warn!(error = %err, "Could not lower the task runner's priority");
    }
}

/// Claim up to `max` due core tasks, run them concurrently and record each
/// outcome. Returns how many were claimed.
pub async fn run_batch(db: &DatabaseConnection, max: u64) -> anyhow::Result<usize> {
    let tasks = queue::claim(db, &queue::CORE_KINDS, None, max).await?;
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
            Ok(()) => queue::complete(db, &task).await,
            Err(e) => {
                let retryable = is_transient(e);
                warn!(task_id = task.id, kind = %task.kind, attempts = task.attempts,
                      retryable, error = %format!("{e:#}"), "Task failed");
                queue::fail(db, &task, &format!("{e:#}"), retryable).await
            }
        };
        if let Err(e) = recorded {
            // The lease expires and the task is claimed again.
            error!(task_id = task.id, error = %e, "Task outcome not recorded");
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
        Err(panic) => {
            let msg = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "non-string panic payload".into());
            Err(anyhow::anyhow!("task panicked: {msg}"))
        }
    }
}

/// Run the core tasks `ids` while any of them is due (tests and one-off
/// tooling; a retry scheduled in the future is not waited for). Scoped to
/// `ids` so concurrent callers sharing the queue never claim each other's
/// tasks.
pub async fn run_tasks_until_settled(
    db: &DatabaseConnection,
    ids: &[i64],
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
                Ok(false) => warn!(task_id = task.id, "Task lease lost while running"),
                Err(e) => warn!(task_id = task.id, error = %e, "Renewing a task lease failed"),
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
                .and_then(|v| v.as_i64())
                .and_then(|v| i32::try_from(v).ok())
                .ok_or_else(|| anyhow::anyhow!("hash task without entry_id"))?;
            Storage::rehash_entry(db, entry_id).await?;
        }
        queue::KIND_METADATA => metadata::extract_metadata(db, &task.hash).await?,
        queue::KIND_FACE_REMATCH => {
            let config = Config::get();
            let outcome = face::rematch_unconfirmed_faces(
                db,
                crate::face_match::MatchParams {
                    threshold: config.face_match_threshold,
                    margin: config.face_match_margin,
                },
                queue::rematch_scope(&task.params),
            )
            .await?;
            info!(%outcome, "Face re-match task complete");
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
fn is_transient(err: &anyhow::Error) -> bool {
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
