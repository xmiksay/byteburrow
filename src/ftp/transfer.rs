//! The data-connection commands of a control connection: `PASV`/`EPSV`
//! open a passive listener ([`passive`]), `STOR`, `LIST` and `NLST` take
//! it, accept the client's data connection, answer `150`, transfer and
//! answer the outcome. The data stream is handed on as a generic reader or
//! writer, so FTPS (#128) can wrap it.

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use super::control::{Conn, not_logged_in};
use super::passive;
use super::proto::{self, EpsvRequest, Reply};

type Outcome = Result<Reply, Reply>;

impl<S> Conn<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    /// A fresh passive listener on the control connection's local address;
    /// a previous one is closed.
    async fn open_passive(&mut self) -> Result<u16, Reply> {
        self.passive = None;
        let listener = self.shared.ports.open(self.local.ip()).await.map_err(|e| {
            tracing::warn!(error = %e, "FTP passive listener failed");
            Reply::new(425, "No passive port available, try again")
        })?;
        let port = listener
            .local_addr()
            .map_err(|_| Reply::new(425, "No passive port available"))?
            .port();
        self.passive = Some(listener);
        Ok(port)
    }

    pub(super) async fn pasv(&mut self) -> Outcome {
        if self.epsv_all {
            // RFC 2428: after `EPSV ALL` only `EPSV` opens a data port.
            return Err(Reply::new(503, "EPSV ALL given, use EPSV"));
        }
        let host = self.shared.passive_host.as_deref();
        let Some(ip) = passive::announce(host, self.local.ip()).await else {
            return Err(Reply::new(425, "No IPv4 address to announce, use EPSV"));
        };
        let port = self.open_passive().await?;
        Ok(proto::pasv_reply(ip, port))
    }

    /// `EPSV`, `EPSV ALL` or `EPSV <protocol>`; a refused one drops the
    /// pending passive listener like any refused command.
    pub(super) async fn epsv(&mut self, arg: Option<&str>) -> Outcome {
        match proto::epsv_request(arg, self.local.ip()) {
            Ok(EpsvRequest::All) => {
                self.epsv_all = true;
                Ok(Reply::new(200, "EPSV ALL ok"))
            }
            Ok(EpsvRequest::Open) => {
                let port = self.open_passive().await?;
                Ok(proto::epsv_reply(port))
            }
            Err(reply) => {
                self.passive = None;
                Err(reply)
            }
        }
    }

    /// The client's data connection on the passive listener (taken: one
    /// transfer per `PASV`), then `150`.
    async fn data(&mut self) -> Result<TcpStream, Reply> {
        let listener = self
            .passive
            .take()
            .ok_or_else(|| Reply::new(425, "Use PASV or EPSV first"))?;
        let stream = passive::accept(listener, self.peer.ip(), self.shared.accept_timeout)
            .await
            .map_err(|_| Reply::new(425, "Cannot open the data connection"))?;
        self.reply(&Reply::new(150, "Opening data connection"))
            .await
            .map_err(|_| Reply::new(426, "Control connection failed"))?;
        Ok(stream)
    }

    /// `STOR`: checked before the data connection is taken, then streamed
    /// through the write path.
    pub(super) async fn stor(&mut self, arg: &str) -> Outcome {
        // A refused command still uses up the `PASV`: its data connection
        // must never serve a later transfer.
        let listener = self.passive.take();
        let rel = self.resolve(arg)?;
        let backend = self.shared.backend.clone();
        backend
            .check_store(self.session().ok_or_else(not_logged_in)?, &rel)
            .await?;
        self.passive = listener;
        let data = self.data().await?;
        let session = self.session().ok_or_else(not_logged_in)?;
        backend.store(session, &rel, data).await?;
        Ok(Reply::new(226, "Transfer complete"))
    }

    /// `LIST` (Unix `ls -l` lines) or `NLST` (names only) of a directory,
    /// or of one file.
    pub(super) async fn list(&mut self, arg: Option<&str>, names_only: bool) -> Outcome {
        let listener = self.passive.take();
        let rel = self.resolve(proto::listing_path(arg).unwrap_or(""))?;
        let backend = self.shared.backend.clone();
        let rows = backend
            .list(self.session().ok_or_else(not_logged_in)?, &rel)
            .await?;
        let now = chrono::Utc::now();
        let mut body = String::new();
        for row in &rows {
            if names_only {
                body.push_str(&row.name);
            } else {
                body.push_str(&proto::list_line(
                    &row.name,
                    row.dir,
                    row.size,
                    row.modified,
                    now,
                ));
            }
            body.push_str("\r\n");
        }
        self.passive = listener;
        let mut data = self.data().await?;
        let idle = self.shared.idle_timeout;
        let sent = tokio::time::timeout(idle, async {
            data.write_all(body.as_bytes()).await?;
            data.shutdown().await
        })
        .await;
        match sent {
            Ok(Ok(())) => Ok(Reply::new(226, "Transfer complete")),
            _ => Err(Reply::new(426, "Data connection closed, transfer aborted")),
        }
    }
}
