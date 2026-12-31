//! FTP for scan-to-FTP devices (ADR 0018, #96): a plain-FTP server inside
//! core, off unless `BYTEBURROW__FTP_ADDR` is set, serving only FTP drops
//! ([`credential`]) — upload-only credentials chrooted to one folder
//! ([`backend`]). Passive mode only, on a small port range for the router
//! firewall. Meant for the LAN: no FTPS yet (#128), so never forward the
//! port. At most [`MAX_CONNECTIONS`] control connections and one logged-in
//! session per drop (#129); libunftp's logs never carry the raw username
//! ([`log`]).

mod backend;
pub mod credential;
mod listen;
pub mod log;
mod path;
mod session;
mod stall;

use anyhow::Context;
use sea_orm::DatabaseConnection;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

use crate::web::rate_limit::RateLimiter;
use backend::DropBackend;
pub use listen::MAX_CONNECTIONS;
use session::{DropAuth, DropSession};

/// Idle control connections are closed, and an upload with no byte fails,
/// after this many seconds.
pub const IDLE_SESSION_TIMEOUT_SECS: u64 = 300;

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
    // A stalled upload fails after the idle timeout, the session closes one
    // idle timeout later (#129).
    let backend = DropBackend::new(
        db.clone(),
        settings.max_upload_bytes,
        Duration::from_secs(settings.idle_timeout_secs),
    );
    let auth = Arc::new(DropAuth::new(db, limiter));
    let mut builder =
        libunftp::ServerBuilder::<DropBackend, DropSession>::with_user_detail_provider(
            Box::new(move || backend.clone()),
            auth.clone(),
        )
        .authenticator(auth)
        .greeting("ByteBurrow FTP drop")
        .logger(slog::Logger::root(log::TracingDrain, slog::o!()))
        .passive_ports(settings.passive_ports.clone())
        .idle_session_timeout(settings.idle_timeout_secs);
    if let Some(host) = &settings.passive_host {
        builder = builder.passive_host(host.as_str());
    }
    let server = builder.build().context("building the FTP server")?;
    tracing::info!(addr = ?local, passive_ports = ?settings.passive_ports, "FTP server listening");
    listen::accept_loop(listener, server).await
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
