//! The SSDP socket (ADR 0022): one UDP socket on `0.0.0.0:1900`, shared
//! with any other SSDP daemon on the router (`SO_REUSEADDR`/`SO_REUSEPORT`),
//! joined to the group on the announce interface. It announces the server
//! (byebye then alive at start, alive again every [`ANNOUNCE_EVERY`]) and
//! answers `M-SEARCH` requests by unicast after a random delay within `MX`.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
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
/// Multicast hops: the LAN only.
const TTL: u32 = 2;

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

/// Announce `device` and answer searches until the socket fails for good.
pub async fn run(socket: UdpSocket, device: Device) -> anyhow::Result<()> {
    let socket = Arc::new(socket);
    let group = SocketAddr::from((GROUP, PORT));
    send_all(&socket, device.notify(false), group).await;
    send_all(&socket, device.notify(true), group).await;
    tracing::info!(location = %device.location, "DLNA server announced over SSDP");
    let pending = Arc::new(Semaphore::new(MAX_PENDING));
    let mut announce = tokio::time::interval(ANNOUNCE_EVERY);
    announce.tick().await;
    let mut buf = vec![0u8; 2048];
    loop {
        tokio::select! {
            _ = announce.tick() => send_all(&socket, device.notify(true), group).await,
            received = socket.recv_from(&mut buf) => {
                let (n, from) = match received {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(error = %e, "SSDP receive failed");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                };
                let Some(search) = ssdp::parse_search(&buf[..n]) else { continue };
                let answers = device.answers(&search.st, &ssdp::http_date(chrono::Utc::now()));
                let Ok(permit) = pending.clone().try_acquire_owned() else { continue };
                if answers.is_empty() {
                    continue;
                }
                let socket = socket.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(jitter(search.mx.min(MAX_DELAY))).await;
                    send_all(&socket, answers, from).await;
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
}
