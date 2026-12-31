//! UPnP/DLNA media server (ADR 0022, #99): our own minimal MediaServer:1 —
//! SSDP discovery ([`ssdp`], [`ssdp_loop`]), the descriptions
//! ([`description`]), ContentDirectory/ConnectionManager over SOAP
//! ([`soap`], [`control`]) answering DIDL-Lite ([`didl`]) over the folder
//! tree and the libraries of the storages an admin flagged `dlna`
//! ([`library`], [`objects`]), and the media files streamed through the
//! read API ([`media`]). Off unless `BYTEBURROW__DLNA_ADDR` is set; no
//! authentication (DLNA has none), so LAN only and read-only.

mod control;
mod description;
mod didl;
mod http;
mod library;
mod media;
mod objects;
mod soap;
mod ssdp;
mod ssdp_loop;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use sea_orm::DatabaseConnection;
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, UdpSocket};
use uuid::Uuid;

pub use http::router;

/// Longest friendly name, in characters.
const MAX_NAME_CHARS: usize = 64;

/// How the DLNA server runs (from [`crate::config::Config`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DlnaSettings {
    /// The HTTP listen address (`DLNA_ADDR`).
    pub addr: String,
    /// The friendly name TVs show (`DLNA_NAME`).
    pub name: String,
    /// The address announced in `LOCATION` and the multicast interface
    /// (`DLNA_ANNOUNCE_IP`); `None` = found at bind time.
    pub announce_ip: Option<Ipv4Addr>,
}

impl DlnaSettings {
    /// Settings from the raw config values; `None` while `addr` is unset or
    /// empty (DLNA off).
    pub fn parse(
        addr: Option<&str>,
        name: &str,
        announce_ip: Option<&str>,
    ) -> anyhow::Result<Option<Self>> {
        let Some(addr) = addr.map(str::trim).filter(|a| !a.is_empty()) else {
            return Ok(None);
        };
        let name = name.trim();
        anyhow::ensure!(
            !name.is_empty()
                && name.chars().count() <= MAX_NAME_CHARS
                && !name.chars().any(char::is_control),
            "invalid configuration: dlna_name must be 1-{MAX_NAME_CHARS} characters, \
             no control characters"
        );
        let announce_ip = announce_ip
            .map(str::trim)
            .filter(|ip| !ip.is_empty())
            .map(str::parse::<Ipv4Addr>)
            .transpose()
            .context("invalid configuration: dlna_announce_ip must be an IPv4 address")?;
        Ok(Some(Self {
            addr: addr.to_string(),
            name: name.to_string(),
            announce_ip,
        }))
    }
}

/// What the HTTP handlers share.
pub struct DlnaServer {
    pub db: DatabaseConnection,
    pub name: String,
    pub uuid: Uuid,
    /// `THUMBNAIL_STORAGE`, for the album art.
    pub thumbnail_dir: PathBuf,
    /// `http://announce-ip:port`, for a request without a usable `Host`.
    pub base: String,
    /// The HTTP listener's port, for a `Host` that names none.
    pub port: u16,
    /// `SystemUpdateID`: the start time, so a restart invalidates a
    /// client's cache (the tree itself sends no events).
    pub update_id: u32,
    /// One `Browse` at a time: the server shares the web runtime's small DB
    /// pool (2 connections by default), and a library page can run a few
    /// aggregates, so a TV paging through it never starves the SPA.
    pub browse_gate: tokio::sync::Semaphore,
}

impl DlnaServer {
    pub fn new(
        db: DatabaseConnection,
        name: &str,
        thumbnail_dir: PathBuf,
        base: SocketAddr,
    ) -> Self {
        let now = chrono::Utc::now().timestamp();
        Self {
            db,
            name: name.to_string(),
            uuid: device_uuid(name, base.port()),
            thumbnail_dir,
            base: format!("http://{base}"),
            port: base.port(),
            update_id: u32::try_from(now.rem_euclid(i64::from(u32::MAX))).unwrap_or(1),
            browse_gate: tokio::sync::Semaphore::new(1),
        }
    }
}

/// A UUID stable across restarts: derived from the friendly name and the
/// HTTP port, so a TV keeps recognising the server.
fn device_uuid(name: &str, port: u16) -> Uuid {
    let digest = Sha256::digest(format!("byteburrow-dlna\0{name}\0{port}"));
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

/// The bound sockets: the HTTP listener, the SSDP socket and the address
/// announced.
pub struct Bound {
    pub http: TcpListener,
    pub ssdp: UdpSocket,
    pub announce: SocketAddr,
}

/// The address of the interface that routes to the SSDP group (no packet
/// is sent: a UDP `connect` only picks the route).
fn default_interface() -> anyhow::Result<Ipv4Addr> {
    let probe = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .context("finding the DLNA announce address")?;
    probe
        .connect((ssdp::GROUP, ssdp::PORT))
        .context("finding the DLNA announce address (no route to 239.255.255.250)")?;
    match probe.local_addr()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Ok(ip),
        other => anyhow::bail!(
            "no IPv4 address to announce the DLNA server on ({other}); \
             set BYTEBURROW__DLNA_ANNOUNCE_IP"
        ),
    }
}

/// Bind the HTTP listener and the SSDP socket; a failure is a startup error
/// naming the setting.
pub async fn bind(settings: &DlnaSettings) -> anyhow::Result<Bound> {
    let http = TcpListener::bind(&settings.addr).await.with_context(|| {
        format!(
            "binding the DLNA server to {} (BYTEBURROW__DLNA_ADDR)",
            settings.addr
        )
    })?;
    let local = http.local_addr().context("the DLNA listen address")?;
    if local.ip().is_unspecified() {
        tracing::warn!(
            addr = %local,
            "the DLNA server listens on every interface; on a router set \
             BYTEBURROW__DLNA_ADDR to the LAN address (docs/dlna.md)"
        );
    }
    let ip = match (settings.announce_ip, local.ip()) {
        (Some(ip), _) => ip,
        (None, IpAddr::V4(ip)) if !ip.is_unspecified() => ip,
        _ => default_interface()?,
    };
    // LAN only (ADR 0022): on a router the route to the SSDP group is often
    // the WAN default route, so a public address is never announced on.
    anyhow::ensure!(
        ssdp_loop::is_lan(IpAddr::V4(ip)),
        "the DLNA announce address {ip} is not a LAN address (private, link-local or \
         loopback); set BYTEBURROW__DLNA_ANNOUNCE_IP (or BYTEBURROW__DLNA_ADDR) to the \
         LAN address"
    );
    let ssdp = ssdp_loop::bind(ip)?;
    Ok(Bound {
        http,
        ssdp,
        announce: SocketAddr::from((ip, local.port())),
    })
}

/// Serve DLNA on `bound` until it fails: the HTTP side and SSDP.
pub async fn serve(
    bound: Bound,
    settings: DlnaSettings,
    db: DatabaseConnection,
    thumbnail_dir: PathBuf,
) -> anyhow::Result<()> {
    let server = Arc::new(DlnaServer::new(
        db,
        &settings.name,
        thumbnail_dir,
        bound.announce,
    ));
    let device = ssdp::Device {
        uuid: server.uuid,
        location: format!("{}/description.xml", server.base),
    };
    tracing::info!(addr = %bound.announce, name = %settings.name, "DLNA server listening");
    let app = router(server);
    tokio::try_join!(
        async {
            let app = app.into_make_service_with_connect_info::<SocketAddr>();
            axum::serve(bound.http, app)
                .await
                .context("DLNA HTTP server")
        },
        ssdp_loop::run(bound.ssdp, device),
    )
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_off_without_an_address_and_validated_with_one() {
        assert_eq!(DlnaSettings::parse(None, "x", None).unwrap(), None);
        assert_eq!(DlnaSettings::parse(Some(" "), "x", None).unwrap(), None);
        let s = DlnaSettings::parse(Some("0.0.0.0:8200"), " Living room ", Some("10.0.0.2"))
            .unwrap()
            .unwrap();
        assert_eq!(s.name, "Living room");
        assert_eq!(s.announce_ip, Some(Ipv4Addr::new(10, 0, 0, 2)));
        assert!(DlnaSettings::parse(Some(":1"), "", None).is_err());
        assert!(DlnaSettings::parse(Some(":1"), "a\nb", None).is_err());
        assert!(DlnaSettings::parse(Some(":1"), &"n".repeat(65), None).is_err());
        assert!(DlnaSettings::parse(Some(":1"), "x", Some("::1")).is_err());
    }

    #[test]
    fn the_device_uuid_is_stable_per_name_and_port() {
        assert_eq!(device_uuid("a", 1), device_uuid("a", 1));
        assert_ne!(device_uuid("a", 1), device_uuid("b", 1));
        assert_ne!(device_uuid("a", 1), device_uuid("a", 2));
    }
}
