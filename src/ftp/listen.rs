//! The FTP accept loop (#129, ADR 0018 amendment): at most
//! [`MAX_CONNECTIONS`] control connections at once, logged in or not, so a
//! flood of idle connections cannot pile up sessions (each lives up to the
//! idle timeout). One more is answered `421` and closed; the others are
//! served by [`control::serve`]. Refusals are logged at most
//! once per [`REFUSAL_LOG_INTERVAL`], with a count ([`RefusalLog`]): a flood
//! must not flood the log (the Omnia's flash) too.

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use super::{Shared, control};

/// Concurrent FTP control connections: a scanner needs one, a few spare
/// leave room for a retry while a dead connection times out.
pub const MAX_CONNECTIONS: usize = 8;

/// The reply to a connection over [`MAX_CONNECTIONS`].
const TOO_MANY: &[u8] = b"421 Too many connections, try again later\r\n";

/// At most one log line about refused connections per this interval.
const REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// Accept connections on `listener` and serve them, at most
/// [`MAX_CONNECTIONS`] at once. Returns only when the listener itself is
/// broken ([`is_fatal`]); every other accept error is logged and retried,
/// so `serve` ends with it like with any failing server.
pub(super) async fn accept_loop(listener: TcpListener, shared: Arc<Shared>) -> anyhow::Result<()> {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut refusals = RefusalLog::default();
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) if is_fatal(&e) => return Err(e).context("FTP listener failed"),
            Err(e) => {
                // Out of file descriptors, a connection gone before it was
                // accepted and the like: back off, keep going.
                tracing::warn!(error = %e, "FTP accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            refuse(stream);
            if let Some(refused) = refusals.refused(Instant::now()) {
                tracing::warn!(%peer, refused, max = MAX_CONNECTIONS, "FTP connections refused: too many connections");
            }
            continue;
        };
        if let Some(refused) = refusals.flush() {
            tracing::warn!(
                refused,
                max = MAX_CONNECTIONS,
                "FTP connections refused: too many connections"
            );
        }
        tracing::info!(%peer, "FTP control connection");
        let local = match stream.local_addr() {
            Ok(local) => local,
            Err(e) => {
                tracing::warn!(%peer, error = %e, "FTP control connection lost");
                continue;
            }
        };
        let shared = shared.clone();
        // The connection logs where the server logs (the global subscriber
        // in production, a capturing one in the log test).
        let connection = async move {
            let _permit = permit;
            let span = tracing::info_span!("ftp", %peer);
            let served = control::serve(stream, peer, local, shared);
            if let Err(e) = tracing::Instrument::instrument(served, span).await {
                tracing::debug!(%peer, error = %e, "FTP control connection ended");
            }
        };
        tokio::spawn(tracing::instrument::WithSubscriber::with_current_subscriber(connection));
    }
}

/// Counts refused connections so that one log line covers many: the first
/// refusal of an interval is logged with the ones held back before it, the
/// rest only counted until the interval ends or a connection is accepted
/// again (the flood is over, the count is logged).
#[derive(Default)]
struct RefusalLog {
    last_logged: Option<Instant>,
    held_back: u64,
}

impl RefusalLog {
    /// A connection was refused at `now`: `Some(refusals)` to log now
    /// (this one and the ones held back), `None` while counting.
    fn refused(&mut self, now: Instant) -> Option<u64> {
        self.held_back += 1;
        let due = self
            .last_logged
            .is_none_or(|at| now.duration_since(at) >= REFUSAL_LOG_INTERVAL);
        if !due {
            return None;
        }
        self.last_logged = Some(now);
        Some(std::mem::take(&mut self.held_back))
    }

    /// The refusals held back since the last log line, if any.
    fn flush(&mut self) -> Option<u64> {
        Some(std::mem::take(&mut self.held_back)).filter(|&n| n > 0)
    }
}

/// Answer `421` and close, without a task or a wait: a fresh socket's send
/// buffer takes the line at once, and when it does not, the connection is
/// simply dropped — a flood of refused connections holds nothing open.
/// Accepted edge case: a client that sent bytes before reading the greeting
/// (pipelining `USER`) leaves unread data, so the close is an RST and that
/// client may never see the `421` — it is refused all the same.
fn refuse(stream: TcpStream) {
    let _ = stream.try_write(TOO_MANY);
}

/// An accept error of the listening socket itself, not of one connection or
/// a passing shortage (file descriptors, buffers, memory): retrying cannot
/// help.
fn is_fatal(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EBADF | libc::EINVAL | libc::ENOTSOCK | libc::EFAULT)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_broken_listener_ends_the_loop() {
        for fatal in [libc::EBADF, libc::EINVAL, libc::ENOTSOCK, libc::EFAULT] {
            assert!(is_fatal(&io::Error::from_raw_os_error(fatal)), "{fatal}");
        }
        for passing in [
            libc::EMFILE,
            libc::ENFILE,
            libc::ENOBUFS,
            libc::ENOMEM,
            libc::ECONNABORTED,
            libc::EPROTO,
            libc::EPERM,
            libc::EINTR,
        ] {
            assert!(
                !is_fatal(&io::Error::from_raw_os_error(passing)),
                "{passing}"
            );
        }
        assert!(!is_fatal(&io::Error::other("no OS error")));
    }

    #[test]
    fn refusals_are_logged_once_per_interval_with_a_count() {
        let start = Instant::now();
        let mut log = RefusalLog::default();
        assert_eq!(log.refused(start), Some(1), "the first one at once");
        for i in 1..=100 {
            assert_eq!(log.refused(start + Duration::from_millis(i)), None);
        }
        let later = start + REFUSAL_LOG_INTERVAL;
        assert_eq!(log.refused(later), Some(101), "held back + this one");
        assert_eq!(log.flush(), None, "nothing held back");
        assert_eq!(log.refused(later + Duration::from_secs(1)), None);
        assert_eq!(log.refused(later + Duration::from_secs(2)), None);
        assert_eq!(log.flush(), Some(2), "logged once a connection is accepted");
        assert_eq!(log.flush(), None);
        assert_eq!(
            log.refused(later + Duration::from_secs(3)),
            None,
            "still within the interval of the last line"
        );
    }
}
