//! The task runner's own OS thread, current-thread runtime and DB pool
//! (#92, ADR 0012).

use std::panic::AssertUnwindSafe;
use std::time::Duration;
use uuid::Uuid;

use anyhow::Context;
use sea_orm::DatabaseConnection;
use secrecy::SecretString;
use tokio::sync::oneshot;
use tracing::{error, info, warn};

use super::{panic_message, queue, run_batch};

/// Default nice value for background job threads (lower priority than web server).
/// Range: 0 (normal) to 19 (lowest priority). 10 is a reasonable background level.
const JOB_THREAD_NICE: i32 = 10;

/// How often an idle runner polls the queue when nobody wakes it (retries
/// that became due, tasks enqueued by another process).
const IDLE_POLL: Duration = Duration::from_secs(5);

/// Executes core's own task kinds from the durable queue, on a dedicated
/// low-priority **current-thread** runtime on its own OS thread
/// ([`TaskRunner::spawn`]), so it never competes with the web runtime's
/// workers beyond that one (`nice`d) thread. With `concurrency > 1` the
/// claimed tasks run concurrently on it (they are I/O-bound; CPU-heavy
/// steps such as EXIF parsing are in `spawn_blocking`, long loops yield).
///
/// It has its **own DB pool**, opened on its runtime: a sqlx connection
/// stays registered with the I/O driver of the runtime that opened it, so a
/// pool shared with the web runtime would let web queries wait on this
/// `nice`d thread. Nothing it runs touches the web pool (every runner code
/// path takes the `db` passed in; no global connection exists). It claims
/// tasks exactly as an external worker will (lease + `SKIP LOCKED`), so
/// nothing is lost on restart: an interrupted task's lease expires and it is
/// claimed again.
pub struct TaskRunner {
    database_url: SecretString,
    pool_size: u32,
    concurrency: u64,
    /// Claim only these task ids (tests sharing the queue); `None` claims
    /// every due core task.
    only: Option<Vec<Uuid>>,
    /// Leave the worker kinds (`metadata`) to workers seen within this
    /// window; zero (the default) never defers.
    worker_grace: Duration,
}

/// The running runner: [`Self::exited`] reports its death, dropping the
/// handle (or [`Self::stop`]) stops it.
pub struct RunnerHandle {
    stop: oneshot::Sender<()>,
    exited: oneshot::Receiver<String>,
}

impl RunnerHandle {
    /// Resolves once the runner thread has ended, with the cause. The
    /// runner never ends on its own, so for `serve` this is a failure.
    pub async fn exited(self) -> String {
        self.exited
            .await
            .unwrap_or_else(|_| "the runner thread ended without a cause".into())
    }

    /// Stop the runner and wait until its thread has ended (in-flight tasks
    /// are dropped; their leases expire and they are claimed again).
    pub async fn stop(self) -> String {
        let Self { stop, mut exited } = self;
        drop(stop);
        (&mut exited)
            .await
            .unwrap_or_else(|_| "the runner thread ended without a cause".into())
    }
}

impl TaskRunner {
    /// A runner with a pool of `pool_size` connections to `database_url`
    /// (`Config::task_pool_size`) running up to `concurrency` tasks at once.
    pub fn new(database_url: SecretString, pool_size: u32, concurrency: usize) -> Self {
        let concurrency = concurrency.max(1);
        info!(
            concurrency,
            pool_size,
            nice = JOB_THREAD_NICE,
            "Task runner sizes"
        );
        Self {
            database_url,
            pool_size,
            concurrency: concurrency as u64,
            only: None,
            worker_grace: Duration::ZERO,
        }
    }

    /// Leave `metadata` to the workers while one was seen within `grace`
    /// (`BYTEBURROW__WORKER_GRACE_SECS`, ADR 0010 amendment).
    pub fn worker_grace(mut self, grace: Duration) -> Self {
        self.worker_grace = grace;
        self
    }

    /// Restrict the runner to the task ids `ids` (tests sharing the queue).
    pub fn only(mut self, ids: Vec<Uuid>) -> Self {
        self.only = Some(ids);
        self
    }

    /// Start the runner on its own OS thread and return once its runtime
    /// and pool are up. Both are built *on* that thread, so a failed thread
    /// spawn never drops a runtime inside the caller's async context and
    /// the pool's connections belong to the runner's runtime.
    pub async fn spawn(self) -> anyhow::Result<RunnerHandle> {
        let (ready_tx, ready_rx) = oneshot::channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        let (exit_tx, exit_rx) = oneshot::channel();
        std::thread::Builder::new()
            .name("job-runner".into())
            .spawn(move || {
                let cause = match std::panic::catch_unwind(AssertUnwindSafe(|| {
                    self.main(ready_tx, stop_rx)
                })) {
                    Ok(Ok(())) => "stopped".to_string(),
                    Ok(Err(e)) => format!("{e:#}"),
                    Err(panic) => format!("panicked: {}", panic_message(&*panic)),
                };
                let _ = exit_tx.send(cause);
            })
            .context("failed to spawn the job runner thread")?;
        match ready_rx.await {
            Ok(started) => started?,
            // The thread ended before reporting readiness (a panic during
            // startup): its exit cause says why.
            Err(_) => {
                let cause = exit_rx.await.unwrap_or_else(|_| "no cause".into());
                anyhow::bail!("the job runner thread exited during startup: {cause}");
            }
        }
        Ok(RunnerHandle {
            stop: stop_tx,
            exited: exit_rx,
        })
    }

    /// The runner thread: build the runtime and the pool, report readiness,
    /// then claim until `stop` resolves (its sender sent or dropped).
    fn main(
        self,
        ready: oneshot::Sender<anyhow::Result<()>>,
        stop: oneshot::Receiver<()>,
    ) -> anyhow::Result<()> {
        lower_priority();
        let Self {
            database_url,
            pool_size,
            concurrency,
            only,
            worker_grace,
        } = self;
        let started = runtime().and_then(|runtime| {
            let db = runtime
                .block_on(crate::connect(&database_url, pool_size))
                .context("failed to connect the task runner's database pool")?;
            Ok((runtime, db))
        });
        let (runtime, db) = match started {
            Ok(started) => started,
            Err(e) => {
                let _ = ready.send(Err(e));
                anyhow::bail!("task runner startup failed");
            }
        };
        let _ = ready.send(Ok(()));
        runtime.block_on(async move {
            info!("Task runner started");
            tokio::select! {
                _ = stop => {}
                _ = claim_loop(&db, concurrency, only.as_deref(), worker_grace) => {}
            }
            if let Err(e) = db.close().await {
                warn!(error = %e, "Closing the task runner's pool failed");
            }
        });
        Ok(())
    }
}

/// Claim and run due tasks forever; a worker kind only while no worker
/// serving it was seen within `worker_grace`.
async fn claim_loop(
    db: &DatabaseConnection,
    concurrency: u64,
    only: Option<&[Uuid]>,
    worker_grace: Duration,
) {
    let mut wake = queue::subscribe();
    loop {
        let batch = async {
            let served = queue::served_kinds(db, worker_grace).await?;
            run_batch(db, &queue::claimable_core_kinds(&served), only, concurrency).await
        };
        match batch.await {
            Ok(0) => queue::wait_for_work(&mut wake, IDLE_POLL).await,
            Ok(_) => {}
            Err(e) => {
                error!(error = %e, "Task runner: claiming failed");
                tokio::time::sleep(IDLE_POLL).await;
            }
        }
    }
}

/// The runner's current-thread runtime.
fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .thread_name("byteburrow-job")
        // Blocking-pool threads (`spawn_blocking`) get the same absolute
        // priority; the runtime's own thread is lowered in `main`.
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

#[cfg(test)]
mod tests;
