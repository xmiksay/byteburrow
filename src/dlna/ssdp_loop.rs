//! The SSDP socket (ADR 0022): one UDP socket on `0.0.0.0:1900`, shared
//! with any other SSDP daemon on the router (`SO_REUSEADDR`/`SO_REUSEPORT`),
//! joined to the group on the announce interface. It announces the server
//! (byebye then alive at start, alive again every [`ANNOUNCE_EVERY`], each
//! burst sent twice against UDP loss, byebye when it stops — the future
//! dropped on shutdown included) and answers `M-SEARCH` requests from LAN
//! addresses ([`is_lan`]) by unicast after a random delay within `MX` — at
//! most [`MAX_PENDING`] per [`MIN_HOLD`], whatever `MX` says.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::Semaphore;

use super::ssdp::{self, Device, GROUP, PORT};

/// How often `ssdp:alive` is repeated (well inside `max-age`).
pub const ANNOUNCE_EVERY: Duration = Duration::from_secs(300);
/// Longest delay before an `M-SEARCH` answer, whatever `MX` says.
const MAX_DELAY: Duration = Duration::from_secs(3);
/// Answers waiting for their delay at once; more searches are dropped (a
/// flood never piles up tasks).
const MAX_PENDING: usize = 32;
/// How long an answer holds its slot at least: with `MX: 0` the slots would
/// come back at once, so this caps the answers at [`MAX_PENDING`] per
/// second — no LAN host can turn the server into a fast reflector.
const MIN_HOLD: Duration = Duration::from_secs(1);
/// Multicast hops: the LAN only.
const TTL: u32 = 2;
/// The gap between the two copies of an announcement burst.
const REPEAT_AFTER: Duration = Duration::from_millis(200);

/// Whether `ip` is a LAN address: private, link-local or loopback (IPv6:
/// unique local, link-local or loopback). Only
/// these are announced on or answered — a search from anywhere else (the
/// WAN side of a router, a spoofed source) gets nothing, so the server
/// never amplifies traffic towards the internet.
pub fn is_lan(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local() || ip.is_loopback(),
        // Unique local (fc00::/7) and link-local (fe80::/10); a v4-mapped
        // address is judged as IPv4.
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => is_lan(IpAddr::V4(v4)),
            None => {
                ip.is_loopback()
                    || (ip.segments()[0] & 0xfe00) == 0xfc00
                    || (ip.segments()[0] & 0xffc0) == 0xfe80
            }
        },
    }
}

/// Bind the SSDP socket and join the group on `interface`.
pub fn bind(interface: Ipv4Addr) -> anyhow::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .context("creating the SSDP socket")?;
    socket.set_reuse_address(true).context("SO_REUSEADDR")?;
    #[cfg(unix)]
    socket.set_reuse_port(true).context("SO_REUSEPORT")?;
    let any = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT);
    socket
        .bind(&any.into())
        .context("binding the SSDP socket to 0.0.0.0:1900")?;
    socket
        .join_multicast_v4(&GROUP, &interface)
        .with_context(|| format!("joining the SSDP group on {interface}"))?;
    socket
        .set_multicast_if_v4(&interface)
        .context("IP_MULTICAST_IF")?;
    socket
        .set_multicast_ttl_v4(TTL)
        .context("IP_MULTICAST_TTL")?;
    socket
        .set_multicast_loop_v4(true)
        .context("IP_MULTICAST_LOOP")?;
    // Only the groups joined on this socket — on the announce interface —
    // reach it, not searches multicast on another (e.g. a WAN with private
    // upstream addressing).
    #[cfg(target_os = "linux")]
    socket
        .set_multicast_all_v4(false)
        .context("IP_MULTICAST_ALL")?;
    socket
        .set_nonblocking(true)
        .context("non-blocking SSDP socket")?;
    UdpSocket::from_std(socket.into()).context("registering the SSDP socket")
}

async fn send_all(socket: &UdpSocket, messages: Vec<String>, to: SocketAddr) {
    for msg in messages {
        if let Err(e) = socket.send_to(msg.as_bytes(), to).await {
            tracing::warn!(error = %e, %to, "SSDP send failed");
        }
    }
}

/// A random delay in `0..=max` (answers to one search spread out).
fn jitter(max: Duration) -> Duration {
    let millis = u64::try_from(max.as_millis()).unwrap_or(0);
    Duration::from_millis(uuid::Uuid::new_v4().as_u128() as u64 % (millis + 1))
}

/// `messages` to `to` twice, [`REPEAT_AFTER`] apart.
async fn burst(socket: &UdpSocket, messages: Vec<String>, to: SocketAddr) {
    send_all(socket, messages.clone(), to).await;
    tokio::time::sleep(REPEAT_AFTER).await;
    send_all(socket, messages, to).await;
}

/// Sends `ssdp:byebye` when dropped — when [`run`] ends or its future is
/// dropped because `serve` stops —, so TVs drop the server at once instead
/// of after `max-age`. Sent without waiting: a few small datagrams on a
/// UDP socket go out at once.
struct ByeOnDrop {
    socket: Arc<UdpSocket>,
    messages: Vec<String>,
}

impl Drop for ByeOnDrop {
    fn drop(&mut self) {
        let group = SocketAddr::from((GROUP, PORT));
        for msg in &self.messages {
            if let Err(e) = self.socket.try_send_to(msg.as_bytes(), group) {
                tracing::warn!(error = %e, "SSDP byebye failed");
            }
        }
        tracing::info!("DLNA server said byebye over SSDP");
    }
}

/// Announce `device` and answer searches until the socket fails for good.
pub async fn run(socket: UdpSocket, device: Device) -> anyhow::Result<()> {
    let socket = Arc::new(socket);
    let group = SocketAddr::from((GROUP, PORT));
    send_all(&socket, device.notify(false), group).await;
    let _bye = ByeOnDrop {
        socket: socket.clone(),
        messages: device.notify(false),
    };
    burst(&socket, device.notify(true), group).await;
    tracing::info!(location = %device.location, "DLNA server announced over SSDP");
    let pending = Arc::new(Semaphore::new(MAX_PENDING));
    let mut announce = tokio::time::interval(ANNOUNCE_EVERY);
    announce.tick().await;
    let mut buf = vec![0u8; 2048];
    loop {
        tokio::select! {
            _ = announce.tick() => burst(&socket, device.notify(true), group).await,
            received = socket.recv_from(&mut buf) => {
                let (n, from) = match received {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(error = %e, "SSDP receive failed");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                };
                if !is_lan(from.ip()) {
                    continue;
                }
                let Some(search) = ssdp::parse_search(&buf[..n]) else { continue };
                let answers = device.answers(&search.st, &ssdp::http_date(chrono::Utc::now()));
                let Ok(permit) = pending.clone().try_acquire_owned() else { continue };
                if answers.is_empty() {
                    continue;
                }
                let socket = socket.clone();
                tokio::spawn(async move {
                    let held_until = tokio::time::Instant::now() + MIN_HOLD;
                    tokio::time::sleep(jitter(search.mx.min(MAX_DELAY))).await;
                    send_all(&socket, answers, from).await;
                    tokio::time::sleep_until(held_until).await;
                    drop(permit);
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_stays_within_its_bound() {
        for _ in 0..100 {
            assert!(jitter(Duration::from_millis(50)) <= Duration::from_millis(50));
        }
        assert_eq!(jitter(Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn only_lan_sources_are_answered() {
        for lan in [
            "192.168.1.20",
            "10.0.0.1",
            "172.16.5.5",
            "169.254.1.1",
            "127.0.0.1",
            "::1",
            "fe80::1",
            "fd12:3456::1",
            "::ffff:192.168.1.2",
        ] {
            assert!(is_lan(lan.parse().unwrap()), "{lan}");
        }
        for other in [
            "8.8.8.8",
            "100.64.0.1",
            "172.32.0.1",
            "0.0.0.0",
            "2001:db8::1",
            "2a00:1450::1",
            "::",
            "::ffff:8.8.8.8",
        ] {
            assert!(!is_lan(other.parse().unwrap()), "{other}");
        }
    }
}
