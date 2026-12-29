//! `GET /api/worker/ws`: a worker's control channel (ADR 0010 amendment).
//!
//! After the worker's hello, core pushes work: it claims due tasks of the
//! kinds the worker runs (the queue's `SKIP LOCKED` claim, recorded with the
//! worker in `task.worker_id`) up to the worker's free capacity — on every
//! queue wake, when one of its tasks finishes, and on a slow poll — and sends
//! each as an `assign`. Heartbeats extend leases, `fail` records a failed
//! attempt. The connection is the worker's liveness: `last_seen_at` is
//! refreshed while it lasts, and when it ends (closed, broken, silent,
//! revoked) the worker's leases go back to the queue at once.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use byteburrow_worker::api::{
    CoreMessage, Envelope, PROTOCOL_VERSION, WorkerMessage, announced_face_models,
};
use futures_util::FutureExt;
use sea_orm::DatabaseConnection;
use tracing::{info, warn};

use super::assign::{Prepared, prepare};
use super::hub::Registration;
use super::{PeerIp, WorkerAuth};
use crate::auth::worker::{announce, touch};
use crate::entity::worker;
use crate::job::queue;
use crate::web::AppState;

/// How long a new connection has to say hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Ping and `last_seen_at` refresh interval — at most half of any non-zero
/// `WORKER_GRACE_SECS` (checked here, enforced at config load).
const KEEPALIVE: Duration = Duration::from_secs(30);
const _: () = assert!(2 * KEEPALIVE.as_secs() <= crate::config::MIN_WORKER_GRACE_SECS);
/// A connection silent this long (not even a pong) is dead.
const SILENT_LIMIT: Duration = Duration::from_secs(90);
/// Re-check the queue this often even without a wake (retries that became
/// due, tasks enqueued by another process).
const POLL: Duration = Duration::from_secs(5);
/// Most tasks one worker takes at once.
const MAX_CAPACITY: u32 = 64;
/// Longest failure message stored from a worker.
const MAX_ERROR_CHARS: usize = 1000;
/// A worker that does not take a frame this long (it stopped reading, its
/// TCP connection still up) is dead: without the bound one send would
/// block the whole session — close signal and silence check included.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) async fn ws_handler(
    WorkerAuth(worker): WorkerAuth,
    PeerIp(peer): PeerIp,
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
) -> Response {
    ws.on_upgrade(move |socket| async move {
        let name = worker.name.clone();
        let peer = peer.as_deref().unwrap_or("unknown");
        if let Err(e) = session(socket, state, worker, peer).await {
            warn!(worker = %name, error = %format!("{e:#}"), "Worker session ended");
        }
    })
}

/// What a worker's hello offers, as core uses it.
struct Offer {
    /// The kinds both core hands to workers and this worker runs (`faces`
    /// only with at least one known model).
    kinds: Vec<&'static str>,
    capacity: u32,
    version: String,
    /// Keys of the known face models it serves.
    face_models: Vec<String>,
}

fn accept_hello(msg: WorkerMessage) -> anyhow::Result<Offer> {
    let WorkerMessage::Hello {
        ops,
        capacity,
        worker_version,
        models,
    } = msg
    else {
        bail!("the first message must be a hello");
    };
    if !(1..=MAX_CAPACITY).contains(&capacity) {
        bail!("capacity must be 1–{MAX_CAPACITY}");
    }
    let face_models: Vec<String> = announced_face_models(models.as_ref())
        .iter()
        .map(|m| m.key())
        .collect();
    let kinds = queue::WORKER_KINDS
        .into_iter()
        .filter(|kind| ops.iter().any(|op| op == kind))
        .filter(|kind| *kind != queue::KIND_FACES || !face_models.is_empty())
        .collect();
    Ok(Offer {
        kinds,
        capacity,
        version: worker_version,
        face_models,
    })
}

async fn session(
    mut socket: WebSocket,
    state: Arc<AppState>,
    worker: worker::Model,
    peer: &str,
) -> anyhow::Result<()> {
    let hello = tokio::time::timeout(HELLO_TIMEOUT, recv(&mut socket))
        .await
        .context("no hello in time")??
        .context("closed before the hello")?;
    let Offer {
        kinds,
        capacity,
        version,
        face_models,
    } = accept_hello(hello)?;
    let Some(registration) = state.workers.register(worker.id).await else {
        // An even newer connection of this worker arrived meanwhile.
        let _ = send_frame(&mut socket, Message::Close(None)).await;
        bail!("superseded by a newer connection");
    };
    if registration.superseded {
        // Allowed (a reconnect may beat the old connection's timeout), but
        // two hosts sharing one token would keep kicking each other off.
        warn!(worker = %worker.name, %peer,
              "New connection replaced the worker's live session; two hosts sharing one token?");
    }
    let db = &state.db;
    // Leases left by an earlier session (a core restart, a dropped
    // connection whose cleanup did not run) belong to no live connection.
    queue::release_worker(db, worker.id).await?;
    announce(db, worker.id, &kinds).await?;
    send(
        &mut socket,
        CoreMessage::Welcome {
            heartbeat_secs: queue::LEASE_SECS as u64 / 3,
        },
    )
    .await?;
    info!(worker = %worker.name, %peer, %version, capacity, ?kinds, ?face_models,
          "Worker connected");

    let session = Session {
        db,
        worker: &worker,
        kinds,
        capacity,
        face_models,
    };
    // Catch a panic so the leases below are released on every exit path,
    // not left until they expire.
    let outcome = AssertUnwindSafe(session.drive(&mut socket, &registration))
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("worker session panicked")));

    let released = queue::release_worker(db, worker.id).await;
    if let Err(e) = touch(db, worker.id).await {
        warn!(worker = %worker.name, error = %e, "Recording the disconnect failed");
    }
    drop(registration);
    info!(worker = %worker.name, released = ?released.as_ref().ok(), "Worker disconnected");
    released?;
    outcome
}

struct Session<'a> {
    db: &'a DatabaseConnection,
    worker: &'a worker::Model,
    kinds: Vec<&'static str>,
    capacity: u32,
    face_models: Vec<String>,
}

impl Session<'_> {
    async fn drive(&self, socket: &mut WebSocket, reg: &Registration) -> anyhow::Result<()> {
        let mut wake = queue::subscribe();
        let mut keepalive = tokio::time::interval(KEEPALIVE);
        keepalive.tick().await;
        // A persistent interval, not a per-iteration timeout: frames and
        // refills must not keep postponing the poll.
        let mut poll = tokio::time::interval(POLL);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        poll.tick().await;
        let mut heard = Instant::now();
        self.fill(socket).await?;
        loop {
            tokio::select! {
                biased;
                _ = reg.signals.close.notified() => {
                    let _ = send_frame(socket, Message::Close(None)).await;
                    return Ok(());
                }
                frame = socket.recv() => {
                    let msg = match frame {
                        None | Some(Ok(Message::Close(_))) => return Ok(()),
                        Some(Err(e)) => return Err(e).context("control channel broke"),
                        Some(Ok(msg)) => msg,
                    };
                    heard = Instant::now();
                    if let Message::Text(text) = msg {
                        self.handle(socket, parse(&text)?).await?;
                    }
                }
                _ = reg.signals.refill.notified() => self.fill(socket).await?,
                changed = wake.changed() => {
                    changed.context("queue wake channel closed")?;
                    self.fill(socket).await?;
                }
                _ = poll.tick() => self.fill(socket).await?,
                _ = keepalive.tick() => {
                    if heard.elapsed() > SILENT_LIMIT {
                        bail!("worker silent for {}s", heard.elapsed().as_secs());
                    }
                    if !touch(self.db, self.worker.id).await? {
                        return Ok(()); // revoked (e.g. from the CLI)
                    }
                    send_frame(socket, Message::Ping(Default::default())).await?;
                }
            }
        }
    }

    async fn handle(&self, socket: &mut WebSocket, msg: WorkerMessage) -> anyhow::Result<()> {
        match msg {
            WorkerMessage::Heartbeat { task_id } => {
                if !queue::renew_for_worker(self.db, task_id, self.worker.id).await? {
                    send(socket, CoreMessage::Cancel { task_id }).await?;
                }
            }
            WorkerMessage::Fail {
                task_id,
                error,
                retryable,
            } => {
                if let Some(task) = queue::leased_to(self.db, task_id, self.worker.id).await? {
                    let error: String = error.chars().take(MAX_ERROR_CHARS).collect();
                    warn!(worker = %self.worker.name, %task_id, kind = %task.kind, retryable,
                          %error, "Worker reported a failed task");
                    queue::fail(self.db, &task, &error, retryable).await?;
                }
                self.fill(socket).await?;
            }
            WorkerMessage::Hello { .. } => bail!("a second hello"),
        }
        Ok(())
    }

    /// Claim and assign tasks until the worker's capacity is used or the
    /// queue has nothing due. Tasks that need no worker (not an image, the
    /// content gone) are settled here and free their slot at once.
    async fn fill(&self, socket: &mut WebSocket) -> anyhow::Result<()> {
        if self.kinds.is_empty() {
            return Ok(());
        }
        loop {
            let held = queue::count_leased(self.db, self.worker.id).await?;
            let free = u64::from(self.capacity).saturating_sub(held);
            if free == 0 {
                return Ok(());
            }
            let tasks = queue::claim_for_worker(
                self.db,
                &self.kinds,
                self.worker.id,
                free,
                &self.face_models,
            )
            .await?;
            if tasks.is_empty() {
                return Ok(());
            }
            for task in tasks {
                match prepare(self.db, &task).await {
                    Prepared::Assign(assignment) => {
                        send(socket, CoreMessage::Assign(assignment)).await?;
                    }
                    Prepared::Done => {
                        queue::complete(self.db, &task).await?;
                    }
                    Prepared::Failed { error, retryable } => {
                        queue::fail(self.db, &task, &error, retryable).await?;
                    }
                }
            }
        }
    }
}

async fn recv(socket: &mut WebSocket) -> anyhow::Result<Option<WorkerMessage>> {
    while let Some(frame) = socket.recv().await {
        match frame.context("control channel broke")? {
            Message::Text(text) => return parse(&text).map(Some),
            Message::Close(_) => return Ok(None),
            _ => {}
        }
    }
    Ok(None)
}

fn parse(text: &str) -> anyhow::Result<WorkerMessage> {
    let envelope: Envelope<WorkerMessage> =
        serde_json::from_str(text).context("unreadable message from the worker")?;
    if envelope.v != PROTOCOL_VERSION {
        bail!(
            "the worker speaks protocol v{}, core v{PROTOCOL_VERSION}",
            envelope.v
        );
    }
    Ok(envelope.msg)
}

async fn send(socket: &mut WebSocket, msg: CoreMessage) -> anyhow::Result<()> {
    let text = serde_json::to_string(&Envelope::new(msg)).context("encoding a message")?;
    send_frame(socket, Message::Text(text.into())).await
}

/// Send one frame within [`SEND_TIMEOUT`]; a timeout ends the session like
/// a broken connection, and its cleanup releases the leases.
async fn send_frame(socket: &mut WebSocket, frame: Message) -> anyhow::Result<()> {
    tokio::time::timeout(SEND_TIMEOUT, socket.send(frame))
        .await
        .with_context(|| format!("the worker took no frame for {}s", SEND_TIMEOUT.as_secs()))?
        .context("sending to the worker")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(ops: &[&str], capacity: u32, models: Option<serde_json::Value>) -> WorkerMessage {
        WorkerMessage::Hello {
            ops: ops.iter().map(|s| s.to_string()).collect(),
            capacity,
            worker_version: "1".into(),
            models,
        }
    }

    #[test]
    fn hello_keeps_only_kinds_core_hands_to_workers() {
        let offer = accept_hello(hello(&["metadata", "hash", "x"], 3, None)).unwrap();
        assert_eq!(offer.kinds, [queue::KIND_METADATA]);
        assert_eq!(offer.capacity, 3);
        assert!(accept_hello(hello(&["metadata"], 0, None)).is_err());
        assert!(accept_hello(hello(&["metadata"], MAX_CAPACITY + 1, None)).is_err());
        assert!(
            accept_hello(WorkerMessage::Heartbeat {
                task_id: uuid::Uuid::nil()
            })
            .is_err()
        );
    }

    #[test]
    fn faces_are_offered_only_with_a_known_model() {
        let none = accept_hello(hello(&["faces"], 1, None)).unwrap();
        assert!(none.kinds.is_empty() && none.face_models.is_empty());
        let unknown = serde_json::json!({"faces": ["arcface/9"]});
        assert!(
            accept_hello(hello(&["faces"], 1, Some(unknown)))
                .unwrap()
                .kinds
                .is_empty()
        );
        let sface = byteburrow_worker::api::announce_face_models(&[crate::face::SFACE]);
        let offer = accept_hello(hello(&["faces", "metadata"], 1, Some(sface))).unwrap();
        assert_eq!(offer.kinds, [queue::KIND_METADATA, queue::KIND_FACES]);
        assert_eq!(offer.face_models, ["sface/2021dec"]);
    }

    #[test]
    fn messages_of_another_version_are_refused() {
        assert!(
            parse(r#"{"v":2,"type":"heartbeat","task_id":"00000000-0000-0000-0000-000000000000"}"#)
                .is_err()
        );
        assert!(
            parse(r#"{"v":1,"type":"heartbeat","task_id":"00000000-0000-0000-0000-000000000000"}"#)
                .is_ok()
        );
    }
}
