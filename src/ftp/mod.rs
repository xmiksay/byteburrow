//! FTP for scan-to-FTP devices (ADR 0018, #96): our own minimal plain-FTP
//! server inside core (#142), off unless `BYTEBURROW__FTP_ADDR` is set,
//! serving only FTP drops ([`credential`]) — upload-only credentials
//! chrooted to one folder ([`backend`]). Passive mode only, on a small port
//! range for the router firewall ([`passive`]); the wire format is
//! [`proto`], a connection [`control`] + [`transfer`]. Meant for the LAN:
//! no FTPS yet (#128), so never forward the port. At most
//! [`MAX_CONNECTIONS`] control connections and one logged-in session per
//! drop (#129); the raw username never reaches a log.

mod backend;
mod control;
pub mod credential;
mod listen;
mod passive;
mod path;
mod proto;
mod session;
mod stall;
mod transfer;

use anyhow::Context;
use sea_orm::DatabaseConnection;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

use crate::web::rate_limit::RateLimiter;
use backend::DropBackend;
pub use listen::MAX_CONNECTIONS;
pub use proto::MAX_LINE;
use session::DropAuth;

/// Idle control connections are closed, and an upload with no byte fails,
/// after this many seconds.
pub const IDLE_SESSION_TIMEOUT_SECS: u64 = 300;

/// How long a transfer command waits for the client's passive data
/// connection, in seconds.
pub const PASSIVE_ACCEPT_TIMEOUT_SECS: u64 = 30;

/// How the FTP server runs (from [`crate::config::Config`]).
#[derive(Debug, Clone)]
pub struct FtpSettings {
    /// Data-connection ports offered by `PASV`/`EPSV`.
    pub passive_ports: RangeInclusive<u16>,
    /// Address announced in the `PASV` reply (IPv4 or a DNS name); `None` =
    /// the address the client reached the control connection on.
    pub passive_host: Option<String>,
    /// Largest file a `STOR` may write (`MAX_UPLOAD_BYTES`).
    pub max_upload_bytes: u64,
    /// Idle control connections close, and an upload with no byte fails,
    /// after this many seconds ([`IDLE_SESSION_TIMEOUT_SECS`]; shorter in
    /// tests).
    pub idle_timeout_secs: u64,
    /// A transfer command answers `425` when the client's data connection
    /// does not arrive within this many seconds
    /// ([`PASSIVE_ACCEPT_TIMEOUT_SECS`]; shorter in tests).
    pub accept_timeout_secs: u64,
}

/// Parse a passive port range `first-last` (e.g. `50000-50009`).
pub fn parse_port_range(raw: &str) -> anyhow::Result<RangeInclusive<u16>> {
    let (first, last) = raw
        .trim()
        .split_once('-')
        .context("expected FIRST-LAST, e.g. 50000-50009")?;
    let first: u16 = first.trim().parse().context("invalid first port")?;
    let last: u16 = last.trim().parse().context("invalid last port")?;
    anyhow::ensure!(
        first > 0 && first <= last,
        "the range must be non-empty and not start at 0"
    );
    Ok(first..=last)
}

/// Bind the FTP control port; a failure is a startup error naming the
/// address.
pub async fn bind(addr: &str) -> anyhow::Result<TcpListener> {
    TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding the FTP server to {addr} (BYTEBURROW__FTP_ADDR)"))
}

/// What every control connection of one server shares.
struct Shared {
    backend: DropBackend,
    auth: DropAuth,
    ports: passive::Ports,
    passive_host: Option<String>,
    idle_timeout: Duration,
    accept_timeout: Duration,
}

/// Serve FTP drops on `listener` until the server fails. Failed logins
/// count in `limiter` (the ADR 0013 buckets: `auth_failure_limiter` in
/// production).
pub async fn serve(
    listener: TcpListener,
    settings: FtpSettings,
    db: DatabaseConnection,
    limiter: &'static RateLimiter,
) -> anyhow::Result<()> {
    let local = listener.local_addr().ok();
    let idle_timeout = Duration::from_secs(settings.idle_timeout_secs);
    // A stalled upload fails after the idle timeout (#129); the session
    // then waits for its next command, again at most the idle timeout.
    let shared = Arc::new(Shared {
        backend: DropBackend::new(db.clone(), settings.max_upload_bytes, idle_timeout),
        auth: DropAuth::new(db, limiter),
        ports: passive::Ports::new(settings.passive_ports.clone()),
        passive_host: settings.passive_host.clone(),
        idle_timeout,
        accept_timeout: Duration::from_secs(settings.accept_timeout_secs),
    });
    tracing::info!(addr = ?local, passive_ports = ?settings.passive_ports, "FTP server listening");
    listen::accept_loop(listener, shared).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_ranges_parse_and_reject_nonsense() {
        assert_eq!(
            parse_port_range("50000-50009").expect("range"),
            50000..=50009
        );
        assert_eq!(
            parse_port_range(" 2121 - 2121 ").expect("range"),
            2121..=2121
        );
        for bad in ["", "50000", "50009-50000", "0-10", "a-b", "1-70000"] {
            assert!(parse_port_range(bad).is_err(), "{bad:?} must be refused");
        }
    }
}
