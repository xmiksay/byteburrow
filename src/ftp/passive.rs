//! Passive-mode data connections (`PASV`/`EPSV`; active mode is refused):
//! a listener on a free port of the configured range, bound to the address
//! the client reached the control connection on, that accepts one data
//! connection — only from the control connection's peer address, within
//! the accept timeout (`FtpSettings::accept_timeout_secs`).

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};

/// How long resolving a DNS-name `passive_host` may take before a `PASV`
/// gives up with `425`: a hung resolver must not stall the command.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(3);

/// The passive port range, handed out round-robin so a port just closed is
/// not the next one tried.
pub struct Ports {
    range: RangeInclusive<u16>,
    next: AtomicU16,
}

impl Ports {
    pub fn new(range: RangeInclusive<u16>) -> Self {
        Self {
            next: AtomicU16::new(*range.start()),
            range,
        }
    }

    /// The range's ports, starting at the round-robin position.
    fn order(&self) -> impl Iterator<Item = u16> + '_ {
        let (first, last) = (*self.range.start(), *self.range.end());
        let len = u32::from(last - first) + 1;
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        let offset = u32::from(start.wrapping_sub(first)) % len;
        (0..len).map(move |i| {
            // Below `len`, which fits the range: the sum is a port in it.
            first + u16::try_from((offset + i) % len).unwrap_or(0)
        })
    }

    /// A listener on the first free port of the range on `ip`; `AddrInUse`
    /// when every port is taken.
    pub async fn open(&self, ip: IpAddr) -> io::Result<TcpListener> {
        for port in self.order() {
            match TcpListener::bind(SocketAddr::new(ip, port)).await {
                Ok(listener) => return Ok(listener),
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AddrInUse.into())
    }
}

/// The IPv4 address a `227` reply announces: `passive_host` (an IPv4
/// address or a DNS name, resolved now within [`RESOLVE_TIMEOUT`]) or else
/// the address the client reached the control connection on. `None` when
/// there is none (an IPv6 control connection: the client must use `EPSV`;
/// a name that does not resolve in time to an IPv4 address).
pub async fn announce(passive_host: Option<&str>, local: IpAddr) -> Option<Ipv4Addr> {
    let Some(host) = passive_host else {
        return match local.to_canonical() {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        };
    };
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        return Some(v4);
    }
    let found = tokio::time::timeout(RESOLVE_TIMEOUT, tokio::net::lookup_host((host, 0)))
        .await
        .ok()?
        .ok()?;
    found.into_iter().find_map(|a| match a.ip() {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(_) => None,
    })
}

/// Accept the data connection of the control connection's `peer` on
/// `listener`, within `timeout` (`TimedOut` after it; the listener is
/// closed either way). A connection from any other address is closed at
/// once (it could be anyone on the LAN racing the client to the announced
/// port) and the wait goes on.
pub async fn accept(
    listener: TcpListener,
    peer: IpAddr,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut warned = false;
    loop {
        let (stream, from) = tokio::time::timeout_at(deadline, listener.accept())
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        if same_host(from.ip(), peer) {
            return Ok(stream);
        }
        if !warned {
            tracing::warn!(%from, "FTP data connection from another address refused");
            warned = true;
        }
    }
}

/// The same host, an IPv4-mapped IPv6 address equal to its IPv4 address.
fn same_host(a: IpAddr, b: IpAddr) -> bool {
    a.to_canonical() == b.to_canonical()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_rotate_through_the_range() {
        let ports = Ports::new(50000..=50002);
        let firsts: Vec<u16> = (0..4)
            .map(|_| ports.order().next().expect("a port"))
            .collect();
        assert_eq!(firsts, [50000, 50001, 50002, 50000]);
        let all: Vec<u16> = ports.order().collect();
        assert_eq!(all, [50001, 50002, 50000]);
        let one = Ports::new(2121..=2121);
        assert_eq!(one.order().collect::<Vec<_>>(), [2121]);
        let top = Ports::new(65534..=65535);
        assert_eq!(top.order().collect::<Vec<_>>(), [65534, 65535]);
        assert_eq!(top.order().collect::<Vec<_>>(), [65535, 65534]);
    }

    #[tokio::test]
    async fn the_announced_address_is_the_setting_or_the_local_one() {
        let local: IpAddr = "192.168.1.1".parse().expect("ip");
        assert_eq!(
            announce(None, local).await,
            Some(Ipv4Addr::new(192, 168, 1, 1))
        );
        let mapped: IpAddr = "::ffff:10.0.0.2".parse().expect("ip");
        assert_eq!(
            announce(None, mapped).await,
            Some(Ipv4Addr::new(10, 0, 0, 2))
        );
        assert_eq!(announce(None, "::1".parse().expect("ip")).await, None);
        assert_eq!(
            announce(Some("10.1.2.3"), local).await,
            Some(Ipv4Addr::new(10, 1, 2, 3))
        );
        assert_eq!(
            announce(Some("localhost"), local).await,
            Some(Ipv4Addr::LOCALHOST)
        );
    }

    #[tokio::test]
    async fn only_the_control_peer_may_connect_and_ports_are_reused() {
        let ports = Ports::new(39500..=39509);
        let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let listener = ports.open(loopback).await.expect("a free port");
        let addr = listener.local_addr().expect("addr");
        assert!((39500..=39509).contains(&addr.port()));
        // Another host (127.0.0.2 on the loopback) first: closed unread.
        let stranger = tokio::net::TcpSocket::new_v4().expect("socket");
        stranger
            .bind("127.0.0.2:0".parse().expect("addr"))
            .expect("bind");
        let mut stranger = stranger.connect(addr).await.expect("the stranger connects");
        let client = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            TcpStream::connect(addr).await
        };
        let (accepted, client) =
            tokio::join!(accept(listener, loopback, Duration::from_secs(5)), client);
        let (accepted, client) = (accepted.expect("the peer"), client.expect("connect"));
        assert_eq!(
            accepted.peer_addr().expect("peer"),
            client.local_addr().expect("local")
        );
        let mut byte = [0u8; 1];
        let closed = tokio::io::AsyncReadExt::read(&mut stranger, &mut byte).await;
        assert!(matches!(closed, Ok(0) | Err(_)), "the stranger was dropped");
        assert!(same_host("::ffff:127.0.0.1".parse().expect("ip"), loopback));
        assert!(!same_host("127.0.0.2".parse().expect("ip"), loopback));
    }

    #[tokio::test]
    async fn no_data_connection_in_time_is_a_timeout() {
        let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let listener = TcpListener::bind((loopback, 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let waited = accept(listener, loopback, Duration::from_millis(50)).await;
        let err = waited.expect_err("nobody connected");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        // The listener is closed: its port takes no connection any more.
        assert!(TcpStream::connect(addr).await.is_err());
    }
}
