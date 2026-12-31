//! The FTP accept loop (#129, ADR 0018 amendment): at most
//! [`MAX_CONNECTIONS`] control connections at once, logged in or not, so a
//! flood of idle connections cannot pile up sessions (each lives up to the
//! idle timeout). One more is answered `421` and closed; libunftp serves
//! the others ([`libunftp::Server::service`]).

use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use super::backend::DropBackend;
use super::session::DropSession;

/// Concurrent FTP control connections: a scanner needs one, a few spare
/// leave room for a retry while a dead connection times out.
pub const MAX_CONNECTIONS: usize = 8;

/// The reply to a connection over [`MAX_CONNECTIONS`].
const TOO_MANY: &[u8] = b"421 Too many connections, try again later\r\n";

/// How long writing [`TOO_MANY`] may take before the connection is simply
/// dropped.
const REFUSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Accept connections on `listener` and serve them with `server`, at most
/// [`MAX_CONNECTIONS`] at once. Returns only on an accept error that is
/// not about one connection.
pub(super) async fn accept_loop(
    listener: TcpListener,
    server: libunftp::Server<DropBackend, DropSession>,
) -> anyhow::Result<()> {
    let server = Arc::new(server);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                // Out of file descriptors and the like: back off, keep going.
                tracing::warn!(error = %e, "FTP accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            tracing::warn!(%peer, max = MAX_CONNECTIONS, "FTP connection refused: too many connections");
            tokio::spawn(refuse(stream));
            continue;
        };
        let server = server.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(e) = server.service(stream).await {
                tracing::warn!(%peer, error = %e, "FTP control connection failed");
            }
        });
    }
}

/// Answer `421` and close.
async fn refuse(mut stream: TcpStream) {
    let _ = tokio::time::timeout(REFUSE_TIMEOUT, async {
        stream.write_all(TOO_MANY).await?;
        stream.shutdown().await
    })
    .await;
}
