//! No FTP username or password reaches a log (ADR 0018 amendment, #129,
//! #142): a real server logging at `trace` into a capturing subscriber,
//! driven through a failed login, a password typed as the username, a
//! refused second session (`421`) and lines that are no command.

use crate::common::ftp::{MAX_FAILURES, make_drop, server, settings};
use crate::common::{make_storage, make_user, runtime, test_db};
use byteburrow::web::rate_limit::RateLimiter;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tracing::instrument::WithSubscriber;

/// Every log line, as the `fmt` layer formats it.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("capture")).into_owned()
    }
}

/// One control connection: send lines, read the reply line of each.
async fn session(addr: SocketAddr, lines: &[&str]) -> (BufReader<TcpStream>, Vec<String>) {
    let mut conn = BufReader::new(TcpStream::connect(addr).await.expect("connect"));
    let mut replies = Vec::new();
    let mut greeting = String::new();
    conn.read_line(&mut greeting).await.expect("greeting");
    for line in lines {
        let line = format!("{line}\r\n");
        conn.get_mut()
            .write_all(line.as_bytes())
            .await
            .expect("send");
        let mut reply = String::new();
        conn.read_line(&mut reply).await.expect("reply");
        replies.push(reply);
    }
    (conn, replies)
}

#[test]
fn no_username_or_password_reaches_the_log() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_logs", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let wrong = "Wr0ng-Passw0rd-Typed-By-Hand";
        let limiter: &'static RateLimiter = Box::leak(Box::new(RateLimiter::new(
            MAX_FAILURES * 10,
            Duration::from_secs(60),
        )));
        let capture = Capture::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter("trace")
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        // tracing-core caches a callsite's interest from the thread's own
        // default while only one dispatcher is registered: a callsite first
        // hit by a parallel test (no subscriber) would stay disabled for
        // ours too. A second, idle dispatcher makes it ask every one.
        let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let dispatch = tracing::Dispatch::new(subscriber);
        let (addr, serve) = server(db, limiter, settings()).await;
        tokio::spawn(serve.with_subscriber(dispatch));

        let (_, failed) = session(addr, &[&format!("USER {user}"), &format!("PASS {wrong}")]).await;
        assert!(failed[1].starts_with("530 "), "{failed:?}");
        let (_, swapped) = session(addr, &[&format!("USER {pass}"), &format!("PASS {pass}")]).await;
        assert!(swapped[1].starts_with("530 "), "{swapped:?}");
        // A short all-letter "password" on its own line is verb-shaped.
        let short = "Qzwx";
        let (_, stray) = session(addr, &[&pass, &format!("{pass} {user}"), "XYZ", short]).await;
        assert!(stray.iter().all(|r| r.starts_with("502 ")), "{stray:?}");

        let (first_conn, first) =
            session(addr, &[&format!("USER {user}"), &format!("PASS {pass}")]).await;
        assert!(first[1].starts_with("230 "), "{first:?}");
        let mut second = TcpStream::connect(addr).await.expect("connect");
        let login = format!("USER {user}\r\nPASS {pass}\r\n");
        second.write_all(login.as_bytes()).await.expect("send");
        let mut rest = String::new();
        second.read_to_string(&mut rest).await.expect("read");
        assert!(rest.contains("\r\n421 "), "{rest:?}");
        drop(first_conn);
        // Let the server log the ends of the connections.
        tokio::time::sleep(Duration::from_millis(200)).await;

        let logged = capture.text();
        assert!(logged.contains("FTP command"), "nothing captured: {logged}");
        assert!(logged.contains("PASS"), "{logged}");
        for secret in [pass.as_str(), wrong, short, "QZWX"] {
            assert!(!logged.contains(secret), "{secret:?} logged:\n{logged}");
        }
        // The drop's name is logged as `ftp_drop` once such a drop exists
        // (`credential::loggable_name`); never anywhere else.
        assert!(logged.contains(&format!("ftp_drop={user}")), "{logged}");
        let elsewhere = logged.replace(&format!("ftp_drop={user}"), "");
        assert!(!elsewhere.contains(&user), "the username logged:\n{logged}");
        let _ = std::fs::remove_dir_all(root);
    });
}
