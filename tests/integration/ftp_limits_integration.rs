//! FTP connection limits (#129, ADR 0018 amendment): one logged-in session
//! per drop, its slot given back however the session ends, and at most
//! `MAX_CONNECTIONS` control connections, logged in or not.

use crate::common::ftp::{
    MAX_FAILURES, code, login, login_eventually, make_drop, start, start_idle,
};
use crate::common::{make_storage, make_user, runtime, test_db};
use byteburrow::ftp::MAX_CONNECTIONS;
use byteburrow::web::rate_limit::RateLimiter;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

#[test]
fn a_drop_has_one_session_and_gets_it_back_when_the_session_ends() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_one", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let (other, other_pass) = make_drop(db, &owner, &stor, "").await;
        let addr = start(db).await;

        let mut first = login(addr, &user, &pass).await.expect("first session");
        // More refusals than the limiter allows failures: a refused second
        // session is no failed login.
        for _ in 0..=MAX_FAILURES {
            assert_eq!(code(login(addr, &user, &pass).await), 421, "second");
        }
        second_login_refused_and_closed(addr, &user, &pass).await;
        let mut other_session = login(addr, &other, &other_pass)
            .await
            .expect("another drop is independent");
        first.pwd().await.expect("the first session goes on");
        other_session.quit().await.expect("QUIT");

        // QUIT frees the slot, and so do a disconnect without QUIT and a reset.
        first.quit().await.expect("QUIT");
        let mut ftp = login_eventually(addr, &user, &pass).await;
        ftp.pwd().await.expect("logged in");
        drop(ftp);
        login_and_reset(addr, &user, &pass).await;
        login_eventually(addr, &user, &pass).await;

        // The idle timeout too, while the client still holds the socket.
        let limiter: &'static RateLimiter = Box::leak(Box::new(RateLimiter::new(
            MAX_FAILURES,
            Duration::from_secs(60),
        )));
        let idle = start_idle(db, limiter, u64::MAX, 1).await;
        let _held = login(idle, &user, &pass).await.expect("login");
        login_eventually(idle, &user, &pass).await;
        let _ = std::fs::remove_dir_all(root);
    });
}

/// Read the first reply line of a fresh control connection.
async fn greeting(stream: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    stream.read_line(&mut line).await.expect("greeting");
    line
}

async fn connect(addr: SocketAddr) -> BufReader<TcpStream> {
    BufReader::new(TcpStream::connect(addr).await.expect("connect"))
}

/// A second session's `PASS` gets `421`, then the server closes the
/// connection.
async fn second_login_refused_and_closed(addr: SocketAddr, user: &str, pass: &str) {
    let mut conn = connect(addr).await;
    assert!(greeting(&mut conn).await.starts_with("220"));
    let login = format!("USER {user}\r\nPASS {pass}\r\n");
    conn.get_mut()
        .write_all(login.as_bytes())
        .await
        .expect("send");
    assert!(greeting(&mut conn).await.starts_with("331"), "USER");
    let reply = greeting(&mut conn).await;
    assert!(reply.starts_with("421 "), "{reply:?}");
    let mut rest = String::new();
    conn.read_to_string(&mut rest).await.expect("closed");
    assert_eq!(rest, "", "nothing after 421");
}

/// Log in over a raw control connection (once the drop's previous session
/// is gone), then reset it: RST, no QUIT, no FIN.
async fn login_and_reset(addr: SocketAddr, user: &str, pass: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut conn = connect(addr).await;
        assert!(greeting(&mut conn).await.starts_with("220"));
        let login = format!("USER {user}\r\nPASS {pass}\r\n");
        conn.get_mut()
            .write_all(login.as_bytes())
            .await
            .expect("send");
        assert!(greeting(&mut conn).await.starts_with("331"), "USER");
        if greeting(&mut conn).await.starts_with("230") {
            conn.get_ref().set_zero_linger().expect("linger");
            return;
        }
        assert!(Instant::now() < deadline, "never logged in");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn connections_over_the_cap_get_421_and_are_closed() {
    runtime().block_on(async {
        let db = test_db().await;
        let addr = start(db).await;
        let mut open = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            let mut conn = connect(addr).await;
            assert!(greeting(&mut conn).await.starts_with("220"));
            open.push(conn);
        }

        let mut over = connect(addr).await;
        let mut reply = String::new();
        over.read_to_string(&mut reply)
            .await
            .expect("421, then closed");
        assert!(reply.starts_with("421 "), "{reply:?}");

        // A connection that ends gives its place back.
        drop(open.pop());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let mut conn = connect(addr).await;
            let line = greeting(&mut conn).await;
            if line.starts_with("220") {
                break;
            }
            assert!(line.starts_with("421"), "{line:?}");
            assert!(Instant::now() < deadline, "the place was never freed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
}
