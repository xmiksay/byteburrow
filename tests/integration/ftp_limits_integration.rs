//! FTP connection limits (#129, ADR 0018 amendment): one logged-in session
//! per drop (a second login is `530` until our own FTP server, #142), its
//! slot given back however the session ends, and at most `MAX_CONNECTIONS`
//! control connections, logged in or not.

use crate::common::ftp::{
    MAX_FAILURES, code, login, login_eventually, make_drop, start, start_idle, start_with,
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
        let limiter: &'static RateLimiter = Box::leak(Box::new(RateLimiter::new(
            MAX_FAILURES,
            Duration::from_secs(60),
        )));
        let addr = start_with(db, limiter, u64::MAX).await;

        let mut first = login(addr, &user, &pass).await.expect("first session");
        // More refusals than the limiter allows failures: a refused second
        // session is no failed login, neither of the drop nor of the IP.
        for _ in 0..=MAX_FAILURES {
            assert_eq!(code(login(addr, &user, &pass).await), 530, "second");
        }
        second_login_refused(addr, &user, &pass).await;
        for bucket in [format!("ftp:{user}"), "ip:127.0.0.1".to_owned()] {
            assert!(!limiter.is_limited(&bucket), "{bucket} counted a refusal");
        }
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

/// A client gone mid-`STOR` without FIN or RST (a scanner losing power)
/// holds both sockets open forever: the stalled upload fails after the
/// idle timeout, leaves nothing behind, and the session closes after
/// another, so the drop's slot comes back.
#[test]
fn a_stalled_upload_ends_and_frees_the_slot() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_stall", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let limiter: &'static RateLimiter = Box::leak(Box::new(RateLimiter::new(
            MAX_FAILURES,
            Duration::from_secs(60),
        )));
        let addr = start_idle(db, limiter, u64::MAX, 1).await;

        let mut held = login(addr, &user, &pass).await.expect("login");
        let mut upload = held.put_with_stream("scan.pdf").await.expect("STOR");
        upload.write_all(b"half a scan").await.expect("part");
        upload.flush().await.expect("flush");

        let mut ftp = login_eventually(addr, &user, &pass).await;
        assert!(
            ftp.nlst(None).await.expect("NLST").is_empty(),
            "the stalled upload left nothing"
        );
        let left: Vec<_> = std::fs::read_dir(&root)
            .expect("drop folder")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert!(left.is_empty(), "no temp file stays: {left:?}");
        drop((held, upload));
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

/// A second session's `PASS` gets `530` and the connection stays, not
/// logged in (libunftp cannot answer `421`; #142).
async fn second_login_refused(addr: SocketAddr, user: &str, pass: &str) {
    let mut conn = connect(addr).await;
    assert!(greeting(&mut conn).await.starts_with("220"));
    let login = format!("USER {user}\r\nPASS {pass}\r\n");
    conn.get_mut()
        .write_all(login.as_bytes())
        .await
        .expect("send");
    assert!(greeting(&mut conn).await.starts_with("331"), "USER");
    let reply = greeting(&mut conn).await;
    assert!(reply.starts_with("530 "), "{reply:?}");
    conn.get_mut().write_all(b"PWD\r\n").await.expect("send");
    let reply = greeting(&mut conn).await;
    assert!(reply.starts_with("530 "), "not logged in: {reply:?}");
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
