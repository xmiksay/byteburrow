//! The control loop: connect to core's WebSocket, say hello, run what core
//! assigns (on blocking threads, at most `capacity` at once — core never
//! sends more), heartbeat running tasks and report failures. On any
//! disconnect (or 90 s without a frame from core, which pings every 30 s)
//! it reconnects with exponential backoff; core has released the leases of
//! the old connection by then, so nothing needs resuming.
//!
//! `capacity` bounds the ops actually running in the process, not only the
//! tasks of one connection: an op that outlives its task (cancelled, or its
//! connection dropped) keeps its permit until it returns, and newly
//! assigned tasks wait for one — heartbeated meanwhile. An op's wait on
//! another service ([`Staged::Wait`], the LLM call) gives its permit back
//! and runs under its own bound, [`WAITS`] at a time; the task stays
//! running — heartbeated — until its result is posted, but is reported as
//! `waiting` and, up to the hello's `waits`, no longer counts against
//! `capacity` on either side: a slow LLM never holds up the other ops.
//!
//! The ops may change while the worker runs (the face models finish
//! loading after it connected): the session then ends and the next one
//! announces the new set in its hello.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use futures_util::{SinkExt, StreamExt};
use secrecy::ExposeSecret;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};
use tracing::{info, warn};
use uuid::Uuid;

use crate::api::{
    Assignment, CoreMessage, Envelope, PROTOCOL_VERSION, WorkerMessage, announce_face_models,
};
use crate::config::WorkerConfig;
use crate::http::CoreHttp;
use crate::ops::{Op, OpError, Staged, Wait};

/// How long core gets to answer the hello.
const WELCOME_TIMEOUT: Duration = Duration::from_secs(10);
/// Core pings every 30 s; this long without any frame means the connection
/// is dead (a crashed host, a NAT that dropped the flow).
const SILENT_LIMIT: Duration = Duration::from_secs(90);
/// Ops' waits on other services run at once: one LLM request at a time —
/// a single-slot `llama-server` would only queue more, against the
/// requests' timeout.
const WAITS: usize = 1;

/// The ops a worker serves; a new value reconnects with a new hello.
pub type Ops = watch::Receiver<Vec<Arc<dyn Op>>>;

/// Run forever with a fixed set of ops.
pub async fn run(config: WorkerConfig, ops: Vec<Arc<dyn Op>>) {
    run_watched(config, watch::channel(ops).1).await;
}

/// Run forever: one session per connection, reconnecting with backoff, and
/// re-announcing whenever `ops` changes.
pub async fn run_watched(config: WorkerConfig, mut ops: Ops) {
    let http = Arc::new(CoreHttp::new(&config.http_base, &config.token));
    let permits = Permits {
        cpu: Arc::new(Semaphore::new(config.capacity as usize)),
        wait: Arc::new(Semaphore::new(WAITS)),
    };
    let mut backoff = config.reconnect_min;
    loop {
        let mut welcomed = false;
        let current = ops.borrow_and_update().clone();
        let outcome = session(&config, &current, &mut ops, &http, &permits, &mut welcomed).await;
        match outcome {
            Ok(()) => info!("Disconnected from core"),
            Err(e) => warn!(error = %format!("{e:#}"), "Worker session failed"),
        }
        // A session that got going ends an outage however it ended (a core
        // restart or a network blip is an error): start the backoff over.
        if welcomed {
            backoff = config.reconnect_min;
        }
        tokio::time::sleep(backoff).await;
        backoff = next_backoff(backoff, config.reconnect_max);
    }
}

/// The hello's `models`: the face models the ops serve, if any.
fn announced(ops: &[Arc<dyn Op>]) -> Option<serde_json::Value> {
    let models: Vec<_> = ops.iter().flat_map(|op| op.models()).collect();
    (!models.is_empty()).then(|| announce_face_models(&models))
}

fn next_backoff(current: Duration, max: Duration) -> Duration {
    current.saturating_mul(2).min(max)
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// One connection. `Ok` when core closed it after a welcome, `Err` when it
/// could not be established or broke; `welcomed` is set once core accepted
/// the hello.
async fn session(
    config: &WorkerConfig,
    ops: &[Arc<dyn Op>],
    changes: &mut Ops,
    http: &Arc<CoreHttp>,
    permits: &Permits,
    welcomed: &mut bool,
) -> anyhow::Result<()> {
    let mut request = config
        .ws_url
        .as_str()
        .into_client_request()
        .context("invalid core URL")?;
    let mut auth = HeaderValue::from_str(&format!("Bearer {}", config.token.expose_secret()))
        .context("the worker token is not a valid header value")?;
    auth.set_sensitive(true);
    request.headers_mut().insert("authorization", auth);
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .with_context(|| format!("connecting to {}", config.ws_url))?;

    let waits = if ops.iter().any(|op| op.waits()) {
        WAITS
    } else {
        0
    };
    send(
        &mut socket,
        WorkerMessage::Hello {
            ops: ops.iter().map(|op| op.kind().to_string()).collect(),
            capacity: config.capacity,
            worker_version: env!("CARGO_PKG_VERSION").to_string(),
            models: announced(ops),
            waits: waits as u32,
        },
    )
    .await?;
    let heartbeat = tokio::time::timeout(WELCOME_TIMEOUT, welcome(&mut socket))
        .await
        .context("core did not answer the hello")??;
    *welcomed = true;
    info!(url = %config.ws_url, capacity = config.capacity, "Connected to core");

    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<Event>();
    // Running tasks; a cancelled one is removed and its outcome ignored.
    let mut running: HashSet<Uuid> = HashSet::new();
    // The running tasks past their CPU work, waiting on another service.
    let mut waiting: HashSet<Uuid> = HashSet::new();
    let mut beat = tokio::time::interval(heartbeat);
    beat.tick().await;
    let mut heard = Instant::now();
    // Once the sender is gone the ops are final.
    let mut watching = true;
    loop {
        tokio::select! {
            changed = changes.changed(), if watching => {
                if changed.is_ok() {
                    info!("The worker's ops changed; reconnecting to announce them");
                    return Ok(());
                }
                watching = false;
            }
            () = tokio::time::sleep_until(heard + SILENT_LIMIT) => {
                bail!("core silent for {}s", SILENT_LIMIT.as_secs());
            }
            frame = socket.next() => {
                heard = Instant::now();
                let text = match frame {
                    None | Some(Ok(Message::Close(_))) => return Ok(()),
                    Some(Err(e)) => return Err(e).context("control channel broke"),
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(_)) => continue,
                };
                match parse(&text)? {
                    CoreMessage::Assign(task) => {
                        let task_id = task.task_id;
                        let op = ops.iter().find(|op| op.kind() == task.kind);
                        let busy = busy(running.len(), waiting.len(), waits);
                        match (admit(&running, busy, config.capacity, task_id, op.is_some()), op) {
                            (Admit::Run, Some(op)) => {
                                running.insert(task_id);
                                spawn(op.clone(), task, http.clone(), permits.clone(), done_tx.clone());
                            }
                            (Admit::Refuse(error), _) => {
                                send(&mut socket, fail(task_id, &OpError::retryable(error))).await?;
                            }
                            (Admit::Run | Admit::Duplicate, _) => {}
                        }
                    }
                    CoreMessage::Cancel { task_id } => {
                        running.remove(&task_id);
                        waiting.remove(&task_id);
                    }
                    CoreMessage::Welcome { .. } => {}
                }
            }
            Some(event) = done_rx.recv() => {
                let (task_id, outcome) = match event {
                    Event::Waiting(task_id) => {
                        if running.contains(&task_id) && waiting.insert(task_id) {
                            send(&mut socket, WorkerMessage::Waiting { task_id }).await?;
                        }
                        continue;
                    }
                    Event::Done(task_id, outcome) => (task_id, outcome),
                };
                waiting.remove(&task_id);
                if running.remove(&task_id)
                    && let Err(e) = outcome
                {
                    if e.lease_lost {
                        info!(%task_id, error = %e, "Task no longer leased to this worker, dropped");
                    } else {
                        warn!(%task_id, error = %e, retryable = e.retryable, "Task failed");
                        send(&mut socket, fail(task_id, &e)).await?;
                    }
                }
            }
            _ = beat.tick() => {
                for task_id in running.iter().copied().collect::<Vec<_>>() {
                    send(&mut socket, WorkerMessage::Heartbeat { task_id }).await?;
                }
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Admit {
    Run,
    /// Already running: core re-claimed a task whose lease lapsed under
    /// this worker. The next heartbeat renews the new lease and the running
    /// op's result completes it, so the second assign is ignored.
    Duplicate,
    Refuse(&'static str),
}

/// The running tasks that count against `capacity`: all but the waiting
/// ones, of which at most `waits` are let off (core counts the same way).
fn busy(running: usize, waiting: usize, waits: usize) -> usize {
    running.saturating_sub(waiting.min(waits))
}

fn admit(
    running: &HashSet<Uuid>,
    busy: usize,
    capacity: u32,
    task_id: Uuid,
    supported: bool,
) -> Admit {
    if running.contains(&task_id) {
        Admit::Duplicate
    } else if !supported {
        Admit::Refuse("unsupported kind")
    } else if busy >= capacity as usize {
        Admit::Refuse("over capacity")
    } else {
        Admit::Run
    }
}

/// What a spawned task tells its session.
enum Event {
    /// Its CPU work is done; it now waits on another service.
    Waiting(Uuid),
    /// It finished.
    Done(Uuid, Result<(), OpError>),
}

/// The process-wide bounds: `cpu` for running ops (`capacity`), `wait`
/// for their waits on other services ([`WAITS`]).
#[derive(Clone)]
struct Permits {
    cpu: Arc<Semaphore>,
    wait: Arc<Semaphore>,
}

/// Once a CPU permit is free, run `op` on a blocking thread and post its
/// result; the permit is held until the op returns. An op's wait runs after
/// it, under a wait permit, and posts the result.
fn spawn(
    op: Arc<dyn Op>,
    task: Assignment,
    http: Arc<CoreHttp>,
    permits: Permits,
    done: mpsc::UnboundedSender<Event>,
) {
    tokio::spawn(async move {
        let task_id = task.task_id;
        // The semaphores are never closed; should one be, report a retry.
        let closed = || OpError::retryable("worker shutting down");
        let Ok(permit) = permits.cpu.acquire_owned().await else {
            let _ = done.send(Event::Done(task_id, Err(closed())));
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
            Ok(Ok(Some(wait))) => match permits.wait.acquire_owned().await {
                // Reported waiting only once its call can run: a task
                // queued behind another wait still counts as busy.
                Ok(permit) => {
                    let _ = done.send(Event::Waiting(task_id));
                    finish(wait, task_id, http, permit).await
                }
                Err(_) => Err(closed()),
            },
        };
        let _ = done.send(Event::Done(task_id, outcome));
    });
}

/// Run an op's `wait` on a blocking thread, holding `permit`, and post the
/// output.
async fn finish(
    wait: Wait,
    task_id: Uuid,
    http: Arc<CoreHttp>,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<(), OpError> {
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        http.post_result(task_id, &wait())
    })
    .await
    .unwrap_or_else(|_| Err(OpError::retryable("the op panicked")))
}

fn fail(task_id: Uuid, e: &OpError) -> WorkerMessage {
    WorkerMessage::Fail {
        task_id,
        error: e.message.clone(),
        retryable: e.retryable,
    }
}

/// Wait for core's welcome; returns the heartbeat interval.
async fn welcome(socket: &mut Socket) -> anyhow::Result<Duration> {
    while let Some(frame) = socket.next().await {
        match frame.context("control channel broke")? {
            Message::Text(text) => match parse(&text)? {
                CoreMessage::Welcome { heartbeat_secs } => {
                    return Ok(Duration::from_secs(heartbeat_secs.max(1)));
                }
                other => bail!("expected a welcome, got {other:?}"),
            },
            Message::Close(frame) => bail!("core refused the hello: {frame:?}"),
            _ => {}
        }
    }
    bail!("core closed the connection before the welcome")
}

fn parse(text: &str) -> anyhow::Result<CoreMessage> {
    let envelope: Envelope<CoreMessage> =
        serde_json::from_str(text).context("unreadable message from core")?;
    if envelope.v != PROTOCOL_VERSION {
        bail!(
            "core speaks protocol v{}, this worker v{PROTOCOL_VERSION}",
            envelope.v
        );
    }
    Ok(envelope.msg)
}

async fn send(socket: &mut Socket, msg: WorkerMessage) -> anyhow::Result<()> {
    let text = serde_json::to_string(&Envelope::new(msg)).context("encoding a message")?;
    socket
        .send(Message::Text(text.into()))
        .await
        .context("sending to core")
}

#[cfg(test)]
mod tests;
