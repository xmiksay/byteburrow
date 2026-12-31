//! One FTP control connection (#142): greeting, a bounded command line at
//! a time ([`proto::MAX_LINE`]) within the idle timeout, login, and the
//! commands of an FTP drop. Generic over the control stream so that FTPS
//! (#128) can hand in a TLS stream; data connections go through
//! [`super::transfer`].

use std::net::SocketAddr;
use std::sync::Arc;

use secrecy::SecretString;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use super::backend::denied;
use super::proto::{self, Command, Reply};
use super::session::{DropSession, Login};
use super::{Shared, path};

/// What the server says first.
const GREETING: &str = "ByteBurrow FTP drop";

/// The reply to a command that needs a logged-in session.
pub(super) fn not_logged_in() -> Reply {
    Reply::new(530, "Please log in with USER and PASS")
}

/// Whether the connection goes on after a command.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Flow {
    Continue,
    Close,
}

/// Where a connection stands in the login.
enum Auth {
    Fresh,
    /// `USER` given, `PASS` expected.
    User(SecretString),
    LoggedIn(Box<DropSession>),
}

/// A control connection's state.
pub(super) struct Conn<S> {
    io: BufReader<S>,
    pub(super) peer: SocketAddr,
    pub(super) local: SocketAddr,
    pub(super) shared: Arc<Shared>,
    auth: Auth,
    /// The current directory below the drop folder (`""` = the folder).
    pub(super) cwd: String,
    /// The listener of the last `PASV`/`EPSV`, taken by the next transfer.
    pub(super) passive: Option<TcpListener>,
    /// `EPSV ALL` was given: `PASV` is refused from then on (RFC 2428).
    pub(super) epsv_all: bool,
    /// The `RNFR` path, valid for the very next command only.
    rename_from: Option<String>,
}

/// One line read from the control connection.
enum Line {
    Command(Vec<u8>),
    TooLong,
    Eof,
}

/// Serve one control connection until `QUIT`, the client leaves, the idle
/// timeout, an over-long line or a refused second session (#142).
pub(super) async fn serve<S>(
    stream: S,
    peer: SocketAddr,
    local: SocketAddr,
    shared: Arc<Shared>,
) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut conn = Conn {
        io: BufReader::new(stream),
        peer,
        local,
        shared,
        auth: Auth::Fresh,
        cwd: String::new(),
        passive: None,
        epsv_all: false,
        rename_from: None,
    };
    conn.reply(&Reply::new(220, GREETING)).await?;
    loop {
        let idle = conn.shared.idle_timeout;
        let line = match tokio::time::timeout(idle, conn.read_line()).await {
            Err(_) => {
                conn.reply(&Reply::new(421, "Idle timeout, closing the connection"))
                    .await?;
                return Ok(());
            }
            Ok(line) => line?,
        };
        let line = match line {
            Line::Command(line) => line,
            Line::Eof => return Ok(()),
            Line::TooLong => {
                conn.reply(&Reply::new(500, "Line too long, closing the connection"))
                    .await?;
                return Ok(());
            }
        };
        let Some(command) = proto::parse(&line) else {
            conn.passive = None;
            conn.reply(&Reply::new(500, "Syntax error")).await?;
            continue;
        };
        tracing::debug!(verb = command.verb(), "FTP command");
        if conn.handle(command).await? == Flow::Close {
            return Ok(());
        }
    }
}

impl<S> Conn<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    /// The next command line, at most [`proto::MAX_LINE`] bytes buffered.
    async fn read_line(&mut self) -> std::io::Result<Line> {
        let mut line = Vec::new();
        let limit = u64::try_from(proto::MAX_LINE).unwrap_or(u64::MAX);
        (&mut self.io)
            .take(limit)
            .read_until(b'\n', &mut line)
            .await?;
        Ok(if line.ends_with(b"\n") {
            Line::Command(line)
        } else if line.len() >= proto::MAX_LINE {
            Line::TooLong
        } else {
            // The client closed mid-line (or before any).
            Line::Eof
        })
    }

    /// Send `reply` within the idle timeout: a client that sends commands
    /// but never reads the replies must not hold its place in the cap
    /// forever once the socket buffers are full. `TimedOut` ends the
    /// connection.
    pub(super) async fn reply(&mut self, reply: &Reply) -> std::io::Result<()> {
        let stream = self.io.get_mut();
        let sent = tokio::time::timeout(self.shared.idle_timeout, async {
            stream.write_all(reply.to_wire().as_bytes()).await?;
            stream.flush().await
        })
        .await;
        sent.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
    }

    /// Reply and go on.
    async fn send(&mut self, reply: Reply) -> std::io::Result<Flow> {
        self.reply(&reply).await?;
        Ok(Flow::Continue)
    }

    async fn handle(&mut self, command: Command) -> std::io::Result<Flow> {
        // `RNTO` must directly follow its `RNFR`.
        let rename_from = self.rename_from.take();
        match command {
            Command::User(name) => {
                if matches!(self.auth, Auth::LoggedIn(_)) {
                    return self.send(Reply::new(503, "Already logged in")).await;
                }
                self.auth = Auth::User(name);
                self.send(Reply::new(331, "Password required")).await
            }
            Command::Pass(password) => self.pass(password).await,
            Command::Syst => self.send(Reply::new(215, "UNIX Type: L8")).await,
            Command::Feat => {
                self.send(Reply::multi(211, &["Features:", "EPSV", "UTF8", "End"]))
                    .await
            }
            Command::Opts(opt) if opt.trim().eq_ignore_ascii_case("UTF8 ON") => {
                self.send(Reply::new(200, "UTF-8 is always on")).await
            }
            Command::Opts(_) => self.send(Reply::new(501, "Option not supported")).await,
            Command::Noop => self.send(Reply::new(200, "OK")).await,
            Command::Quit => {
                self.reply(&Reply::new(221, "Goodbye")).await?;
                Ok(Flow::Close)
            }
            // Never reads or touches anything (`RETR` included). A refused
            // command uses up the `PASV` like a refused `STOR` does: a data
            // connection opened for it must never serve a later transfer.
            Command::Unsupported(_) => {
                self.passive = None;
                self.send(Reply::new(502, "Command not implemented")).await
            }
            Command::MissingArgument(_) => {
                self.passive = None;
                self.send(Reply::new(501, "Syntax error in arguments"))
                    .await
            }
            command if !matches!(self.auth, Auth::LoggedIn(_)) => {
                debug_assert!(!command.before_login());
                self.send(not_logged_in()).await
            }
            command => {
                let reply = self.logged_in(command, rename_from).await;
                self.send(reply).await
            }
        }
    }

    /// `PASS`: log in, or `421` and close when the drop already has a
    /// session (#142) — that frees this connection's place in the cap.
    async fn pass(&mut self, password: SecretString) -> std::io::Result<Flow> {
        let name = match std::mem::replace(&mut self.auth, Auth::Fresh) {
            Auth::User(name) => name,
            Auth::Fresh => return self.send(Reply::new(503, "Login with USER first")).await,
            logged @ Auth::LoggedIn(_) => {
                self.auth = logged;
                return self.send(Reply::new(503, "Already logged in")).await;
            }
        };
        let shared = self.shared.clone();
        match shared.auth.login(&name, &password, self.peer.ip()).await {
            Login::Ok(session) => {
                self.auth = Auth::LoggedIn(Box::new(session));
                self.cwd.clear();
                self.send(Reply::new(230, "Logged in")).await
            }
            Login::Busy => {
                self.reply(&Reply::new(421, "The FTP drop already has a session"))
                    .await?;
                Ok(Flow::Close)
            }
            Login::Refused => self.send(Reply::new(530, "Login incorrect")).await,
        }
    }

    /// The logged-in session; only called when logged in.
    pub(super) fn session(&mut self) -> Option<&mut DropSession> {
        match &mut self.auth {
            Auth::LoggedIn(session) => Some(session),
            _ => None,
        }
    }

    /// `arg` below the drop folder from the current directory; `550` when
    /// it leaves the folder or is not a valid name.
    pub(super) fn resolve(&self, arg: &str) -> Result<String, Reply> {
        path::resolve(&self.cwd, arg).ok_or_else(denied)
    }

    /// A command of a logged-in session, answered with one reply (the
    /// transfers send their `150` themselves).
    async fn logged_in(&mut self, command: Command, rename_from: Option<String>) -> Reply {
        match self.run(command, rename_from).await {
            Ok(reply) | Err(reply) => reply,
        }
    }

    async fn run(&mut self, command: Command, rename_from: Option<String>) -> Result<Reply, Reply> {
        let backend = self.shared.backend.clone();
        Ok(match command {
            Command::Type(t) => match t.trim().to_ascii_uppercase().as_str() {
                // Data are stored as sent, whatever the type.
                "I" | "L 8" | "A" | "A N" => Reply::new(200, "Type set"),
                _ => Reply::new(504, "Type not supported"),
            },
            // Data are stored as sent: stream mode and file structure are
            // all there is (RFC 1123 minimum), `ALLO` reserves nothing.
            Command::Mode(m) if m.trim().eq_ignore_ascii_case("S") => {
                Reply::new(200, "Mode set to S")
            }
            Command::Mode(_) => Reply::new(504, "Only stream mode (S) is supported"),
            Command::Stru(s) if s.trim().eq_ignore_ascii_case("F") => {
                Reply::new(200, "Structure set to F")
            }
            Command::Stru(_) => Reply::new(504, "Only file structure (F) is supported"),
            Command::Allo => Reply::new(202, "No storage allocation necessary"),
            Command::Pwd => Reply::new(
                257,
                format!(
                    "{} is the current directory",
                    proto::quote_path(&format!("/{}", self.cwd))
                ),
            ),
            Command::Cwd(arg) => self.cwd(&arg).await?,
            Command::Cdup => self.cwd("..").await?,
            Command::Mkd(arg) => {
                let rel = self.resolve(&arg)?;
                let session = self.session().ok_or_else(not_logged_in)?;
                backend.mkdir(session, &rel).await?;
                Reply::new(
                    257,
                    format!("{} created", proto::quote_path(&format!("/{rel}"))),
                )
            }
            Command::Dele(arg) => {
                let rel = self.resolve(&arg)?;
                let session = self.session().ok_or_else(not_logged_in)?;
                backend.delete(session, &rel).await?;
                Reply::new(250, "File deleted")
            }
            Command::Rnfr(arg) => {
                let rel = self.resolve(&arg)?;
                let session = self.session().ok_or_else(not_logged_in)?;
                backend.rename_from(session, &rel).await?;
                self.rename_from = Some(rel);
                Reply::new(350, "Ready for RNTO")
            }
            Command::Rnto(arg) => {
                let from = rename_from.ok_or_else(|| Reply::new(503, "RNFR required first"))?;
                let to = self.resolve(&arg)?;
                let session = self.session().ok_or_else(not_logged_in)?;
                backend.rename(session, &from, &to).await?;
                Reply::new(250, "Renamed")
            }
            Command::Pasv => self.pasv().await?,
            Command::Epsv(arg) => self.epsv(arg.as_deref()).await?,
            Command::Stor(arg) => self.stor(&arg).await?,
            Command::List(arg) => self.list(arg.as_deref(), false).await?,
            Command::Nlst(arg) => self.list(arg.as_deref(), true).await?,
            // Handled before login, in `handle`.
            _ => Reply::new(503, "Bad sequence of commands"),
        })
    }

    async fn cwd(&mut self, arg: &str) -> Result<Reply, Reply> {
        let rel = self.resolve(arg)?;
        let backend = self.shared.backend.clone();
        let session = self.session().ok_or_else(not_logged_in)?;
        backend.cwd(session, &rel).await?;
        self.cwd = rel;
        Ok(Reply::new(250, "Directory changed"))
    }
}
