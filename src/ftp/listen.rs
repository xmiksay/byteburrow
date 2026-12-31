//! The FTP accept loop (#129, ADR 0018 amendment): at most
//! [`MAX_CONNECTIONS`] control connections at once, logged in or not, so a
//! flood of idle connections cannot pile up sessions (each lives up to the
//! idle timeout). One more is answered `421` and closed; libunftp serves
//! the others ([`libunftp::Server::service`]).

use std::io;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use super::backend::DropBackend;
use super::session::DropSession;

/// Concurrent FTP control connections: a scanner needs one, a few spare
/// leave room for a retry while a dead connection times out.
pub const MAX_CONNECTIONS: usize = 8;

/// The reply to a connection over [`MAX_CONNECTIONS`].
const TOO_MANY: &[u8] = b"421 Too many connections, try again later\r\n";

/// Accept connections on `listener` and serve them with `server`, at most
/// [`MAX_CONNECTIONS`] at once. Returns only when the listener itself is
/// broken ([`is_fatal`]); every other accept error is logged and retried,
/// so `serve` ends with it like with any failing server.
pub(super) async fn accept_loop(
    listener: TcpListener,
    server: libunftp::Server<DropBackend, DropSession>,
) -> anyhow::Result<()> {
    let server = Arc::new(server);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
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
            tracing::warn!(%peer, max = MAX_CONNECTIONS, "FTP connection refused: too many connections");
            refuse(stream);
            continue;
        };
        tracing::info!(%peer, "FTP control connection");
        let server = server.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(e) = server.service(stream).await {
                tracing::warn!(%peer, error = %e, "FTP control connection failed");
            }
        });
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
}
