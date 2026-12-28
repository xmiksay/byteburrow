//! The live worker connections of this process: which workers are connected
//! (the admin list), a way to close one (revoke, or a newer connection of
//! the same worker) and a nudge to refill a connection whose task finished
//! over HTTP. Leases themselves live in the DB (`task.worker_id`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::{Notify, OwnedMutexGuard};
use uuid::Uuid;

/// Connections by worker id; at most one per worker.
#[derive(Default)]
pub struct WorkerHub {
    conns: Mutex<HashMap<Uuid, Conn>>,
    /// Held by a worker's session for its whole life, so a replacing
    /// session starts only after the old one released its leases.
    sessions: Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>,
}

struct Conn {
    serial: Uuid,
    signals: Arc<Signals>,
}

/// What a session waits on besides its socket.
#[derive(Default)]
pub struct Signals {
    /// End the session (revoked, or replaced by a newer connection).
    pub close: Notify,
    /// A task of this worker finished: capacity is free again.
    pub refill: Notify,
}

/// A registered session; unregisters itself when dropped.
pub struct Registration {
    hub: Arc<WorkerHub>,
    worker_id: Uuid,
    serial: Uuid,
    pub signals: Arc<Signals>,
    _session: OwnedMutexGuard<()>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut conns = lock(&self.hub.conns);
        if conns.get(&self.worker_id).map(|c| c.serial) == Some(self.serial) {
            conns.remove(&self.worker_id);
        }
    }
}

impl WorkerHub {
    /// Register a session of `worker_id`: an older session of the same
    /// worker is closed first, and this returns only once it has ended.
    pub async fn register(self: &Arc<Self>, worker_id: Uuid) -> Registration {
        let session = lock(&self.sessions).entry(worker_id).or_default().clone();
        self.close(worker_id);
        let guard = session.lock_owned().await;
        let signals = Arc::new(Signals::default());
        let serial = Uuid::now_v7();
        lock(&self.conns).insert(
            worker_id,
            Conn {
                serial,
                signals: signals.clone(),
            },
        );
        Registration {
            hub: self.clone(),
            worker_id,
            serial,
            signals,
            _session: guard,
        }
    }

    /// Close `worker_id`'s connection, if any (it releases its leases).
    pub fn close(&self, worker_id: Uuid) {
        if let Some(conn) = lock(&self.conns).get(&worker_id) {
            // `notify_one` keeps a permit, so a session busy elsewhere sees
            // it on its next wait.
            conn.signals.close.notify_one();
        }
    }

    /// A task of `worker_id` finished: let its session claim more.
    pub fn task_done(&self, worker_id: Uuid) {
        if let Some(conn) = lock(&self.conns).get(&worker_id) {
            conn.signals.refill.notify_one();
        }
    }

    /// The ids of the connected workers.
    pub fn connected(&self) -> HashSet<Uuid> {
        lock(&self.conns).keys().copied().collect()
    }
}

/// The maps stay consistent under a panic elsewhere (every critical
/// section is a single insert/remove/lookup), so a poisoned lock is used
/// as is.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_new_session_closes_and_waits_for_the_old_one() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async {
            let hub = Arc::new(WorkerHub::default());
            let id = Uuid::from_u128(1);
            let first = hub.register(id).await;
            assert_eq!(hub.connected(), HashSet::from([id]));

            let hub2 = hub.clone();
            let second = tokio::spawn(async move { hub2.register(id).await });
            // The old session is told to close but still holds its slot.
            tokio::time::timeout(Duration::from_secs(1), first.signals.close.notified())
                .await
                .expect("old session closed");
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(!second.is_finished(), "waits for the old session");
            drop(first);
            let second = second.await.expect("registered");
            assert_eq!(hub.connected(), HashSet::from([id]), "new one stays");

            hub.task_done(id);
            tokio::time::timeout(Duration::from_secs(1), second.signals.refill.notified())
                .await
                .expect("refill signalled");
            drop(second);
            assert!(hub.connected().is_empty());
        });
    }
}
