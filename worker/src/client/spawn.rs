//! Running one assigned task: its CPU work under a CPU permit, then its
//! wait (the LLM call) under a wait permit — both process-wide bounds.
//!
//! A task's session holds its [`Live`] sender while the task runs; a
//! cancel or the session's end drops it. A task gone by then never starts
//! its wait, so a dead session's queued LLM call cannot hold the single
//! wait permit against the next session. A call already in flight runs to
//! its end (or its `LLM_TIMEOUT_SECS`): the blocking HTTP call cannot be
//! aborted, and giving its permit back early would put a second request
//! on a single-slot `llama-server`. Its output is then not posted.

use std::sync::Arc;

use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use uuid::Uuid;

use crate::api::Assignment;
use crate::http::CoreHttp;
use crate::ops::{Op, OpError, Staged, Wait};

/// The session's end of a running task: dropping it tells the task it is
/// gone (cancelled, or its session ended).
pub(super) type Live = oneshot::Sender<()>;
/// The task's end of [`Live`]; nothing is ever sent, only dropped.
pub(super) type Alive = oneshot::Receiver<()>;

/// A running task in its session: its run number and its [`Live`] handle.
pub(super) struct Running {
    pub(super) run: u64,
    pub(super) _live: Live,
}

/// What a spawned task tells its session, with its run number.
pub(super) enum Event {
    /// Its CPU work is done; it now waits on another service.
    Waiting(Uuid, u64),
    /// It finished.
    Done(Uuid, u64, Result<(), OpError>),
}

/// The process-wide bounds: `cpu` for running ops (`capacity`), `wait`
/// for their waits on other services ([`super::WAITS`]).
#[derive(Clone)]
pub(super) struct Permits {
    pub(super) cpu: Arc<Semaphore>,
    pub(super) wait: Arc<Semaphore>,
}

/// Once a CPU permit is free, run `op` on a blocking thread and post its
/// result; the permit is held until the op returns. An op's wait runs after
/// it, under a wait permit, and posts the result. Returns the task's
/// [`Live`] handle for the session to hold.
pub(super) fn spawn(
    op: Arc<dyn Op>,
    task: Assignment,
    run: u64,
    http: Arc<CoreHttp>,
    permits: Permits,
    done: mpsc::UnboundedSender<Event>,
) -> Live {
    let (live, mut alive) = oneshot::channel();
    tokio::spawn(async move {
        let task_id = task.task_id;
        // The semaphores are never closed; should one be, report a retry.
        let closed = || OpError::retryable("worker shutting down");
        let Ok(permit) = permits.cpu.acquire_owned().await else {
            let _ = done.send(Event::Done(task_id, run, Err(closed())));
            return;
        };
        let core = http.clone();
        let staged = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            match op.run_staged(&task, core.as_ref())? {
                Staged::Done(result) => core.post_result(task_id, &result).map(|()| None),
                Staged::Wait(wait) => Ok(Some(wait)),
            }
        })
        .await;
        let outcome = match staged {
            Err(_) => Err(OpError::retryable("the op panicked")),
            Ok(Err(e)) => Err(e),
            Ok(Ok(None)) => Ok(()),
            Ok(Ok(Some(wait))) => match wait_permit(&permits.wait, &mut alive).await {
                // Reported waiting only once its call can run: a task
                // queued behind another wait still counts as busy.
                Some(permit) => {
                    let _ = done.send(Event::Waiting(task_id, run));
                    finish(wait, task_id, http, permit, alive).await
                }
                None if permits.wait.is_closed() => Err(closed()),
                None => {
                    tracing::info!(%task_id, "Task gone before its wait; skipped");
                    Err(OpError::lease_lost("the task is gone"))
                }
            },
        };
        let _ = done.send(Event::Done(task_id, run, outcome));
    });
    live
}

/// A wait permit for a task still alive; `None` once the task is gone
/// (checked first, so a gone task never takes a free permit) or the
/// semaphore is closed.
pub(super) async fn wait_permit(
    wait: &Arc<Semaphore>,
    alive: &mut Alive,
) -> Option<OwnedSemaphorePermit> {
    tokio::select! {
        biased;
        _ = &mut *alive => None,
        permit = wait.clone().acquire_owned() => permit.ok(),
    }
}

/// Run an op's `wait` on a blocking thread, holding `permit`, and post the
/// output — neither once the task is gone.
pub(super) async fn finish(
    wait: Wait,
    task_id: Uuid,
    http: Arc<CoreHttp>,
    permit: OwnedSemaphorePermit,
    mut alive: Alive,
) -> Result<(), OpError> {
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if gone(&mut alive) {
            return Err(OpError::lease_lost("the task is gone"));
        }
        let output = wait();
        if gone(&mut alive) {
            return Err(OpError::lease_lost("the task is gone"));
        }
        http.post_result(task_id, &output)
    })
    .await
    .unwrap_or_else(|_| Err(OpError::retryable("the op panicked")))
}

/// Whether the task's session dropped its [`Live`] handle.
pub(super) fn gone(alive: &mut Alive) -> bool {
    matches!(alive.try_recv(), Err(TryRecvError::Closed))
}
