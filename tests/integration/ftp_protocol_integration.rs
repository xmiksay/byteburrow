//! The wire protocol of our own FTP drop server (#142, ADR 0018 amendment)
//! over raw control connections: replies of the session-free commands,
//! `502` for everything outside the drop's command set (active mode
//! included), a bounded command line, the passive data connection taken
//! only from the control connection's peer, the `LIST` format a client
//! parses, the pre-login idle timeout and the `421` of a second session
//! freeing its place in the connection cap.

use crate::common::ftp::{
    MAX_FAILURES, login, make_drop, put, server, settings, start, start_idle,
};
use crate::common::{make_storage, make_user, runtime, test_db};
use byteburrow::ftp::FtpSettings;
use byteburrow::ftp::{MAX_CONNECTIONS, MAX_LINE};
use byteburrow::web::rate_limit::RateLimiter;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpSocket, TcpStream};

/// A raw control connection.
struct Raw(BufReader<TcpStream>);

impl Raw {
    async fn connect(addr: SocketAddr) -> Self {
        let mut raw = Self(BufReader::new(
            TcpStream::connect(addr).await.expect("connect"),
        ));
        let hello = raw.line().await;
        assert!(hello.starts_with("220 "), "{hello:?}");
        raw
    }

    async fn line(&mut self) -> String {
        let mut line = String::new();
        self.0.read_line(&mut line).await.expect("reply line");
        line
    }

    async fn send(&mut self, command: &str) {
        let line = format!("{command}\r\n");
        self.0
            .get_mut()
            .write_all(line.as_bytes())
            .await
            .expect("send");
    }

    /// Send `command`, return its (first) reply line.
    async fn ask(&mut self, command: &str) -> String {
        self.send(command).await;
        self.line().await
    }

    /// Everything until the server closes the connection.
    async fn rest(&mut self) -> String {
        let mut rest = String::new();
        self.0.read_to_string(&mut rest).await.expect("read");
        rest
    }

    async fn login(addr: SocketAddr, user: &str, pass: &str) -> Self {
        let mut raw = Self::connect(addr).await;
        assert!(raw.ask(&format!("USER {user}")).await.starts_with("331"));
        let reply = raw.ask(&format!("PASS {pass}")).await;
        assert!(reply.starts_with("230 "), "{reply:?}");
        raw
    }
}

/// The port of a `229` reply.
fn epsv_port(reply: &str) -> u16 {
    reply
        .split("|||")
        .nth(1)
        .and_then(|p| p.split('|').next())
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("an EPSV port in {reply:?}"))
}

/// Open a passive port with `EPSV` and connect to it.
async fn epsv_connect(raw: &mut Raw) -> TcpStream {
    let reply = raw.ask("EPSV").await;
    let port = epsv_port(&reply);
    TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .expect("data connection")
}

fn limiter() -> &'static RateLimiter {
    Box::leak(Box::new(RateLimiter::new(
        MAX_FAILURES,
        Duration::from_secs(60),
    )))
}

#[test]
fn session_free_commands_and_the_unsupported_ones() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_proto", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let addr = start(db).await;

        let mut raw = Raw::connect(addr).await;
        assert_eq!(raw.ask("FEAT").await, "211-Features:\r\n");
        assert_eq!(raw.line().await, " EPSV\r\n");
        assert_eq!(raw.line().await, " UTF8\r\n");
        assert_eq!(raw.line().await, "211 End\r\n");
        assert!(raw.ask("SYST").await.starts_with("215 UNIX"));
        assert!(raw.ask("OPTS UTF8 ON").await.starts_with("200 "));
        assert!(raw.ask("OPTS MLST type").await.starts_with("501 "));
        assert!(raw.ask("NOOP").await.starts_with("200 "));
        for before_login in [
            "PWD",
            "CWD /",
            "PASV",
            "STOR a.pdf",
            "LIST",
            "TYPE I",
            "MODE S",
            "STRU F",
            "ALLO 10",
        ] {
            let reply = raw.ask(before_login).await;
            assert!(reply.starts_with("530 "), "{before_login}: {reply:?}");
        }
        assert!(
            raw.ask("PASS x").await.starts_with("503 "),
            "PASS without USER"
        );
        assert!(raw.ask("RETR a.pdf").await.starts_with("502 "));
        assert!(raw.ask("").await.starts_with("500 "));

        let mut raw = Raw::login(addr, &user, &pass).await;
        assert!(raw.ask("USER again").await.starts_with("503 "));
        assert!(raw.ask("TYPE I").await.starts_with("200 "));
        assert!(raw.ask("TYPE A").await.starts_with("200 "));
        assert!(raw.ask("TYPE E").await.starts_with("504 "));
        for unsupported in [
            "PORT 127,0,0,1,4,1",
            "EPRT |1|127.0.0.1|1025|",
            "RETR a.pdf",
            "APPE a.pdf",
            "REST 10",
            "RMD x",
            "SIZE a.pdf",
            "MDTM a.pdf",
            "MLSD",
            "MLST a.pdf",
            "SITE CHMOD 777 a.pdf",
            "STOU",
            "ABOR",
        ] {
            let reply = raw.ask(unsupported).await;
            assert!(reply.starts_with("502 "), "{unsupported}: {reply:?}");
        }
        assert!(raw.ask("STOR").await.starts_with("501 "), "no argument");
        let reply = raw.ask("STOR a.pdf").await;
        assert!(reply.starts_with("425 "), "no PASV: {reply:?}");
        assert!(raw.ask("RNTO b.pdf").await.starts_with("503 "), "no RNFR");
        let reply = raw.ask("PASV").await;
        assert!(
            reply.starts_with("227 Entering Passive Mode (127,0,0,1,"),
            "{reply:?}"
        );
        let reply = raw.ask("EPSV").await;
        assert!(
            reply.starts_with("229 Entering Extended Passive Mode (|||"),
            "{reply:?}"
        );
        assert!(raw.ask("EPSV ALL").await.starts_with("200 "));
        let reply = raw.ask("PASV").await;
        assert!(reply.starts_with("503 "), "PASV after EPSV ALL: {reply:?}");
        assert!(raw.ask("EPSV").await.starts_with("229 "));
        assert_eq!(
            raw.ask("PWD").await,
            "257 \"/\" is the current directory\r\n"
        );
        assert!(raw.ask("MKD a b").await.starts_with("257 \"/a b\" created"));
        assert!(raw.ask("CWD a b").await.starts_with("250 "));
        assert!(raw.ask("PWD").await.starts_with("257 \"/a b\""));
        assert!(raw.ask("CDUP").await.starts_with("250 "));
        assert!(
            raw.ask("CDUP").await.starts_with("550 "),
            "above the folder"
        );
        assert!(raw.ask("QUIT").await.starts_with("221 "));
        assert_eq!(raw.rest().await, "", "closed after QUIT");
        assert!(root.join("a b").is_dir());
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn an_overlong_command_line_closes_the_connection() {
    runtime().block_on(async {
        let db = test_db().await;
        let addr = start(db).await;
        let mut raw = Raw::connect(addr).await;
        // Exactly the limit and no line end: the server buffered all of it,
        // so its close is a FIN, never a reset that could eat the reply.
        let long = format!("NOOP {}", "x".repeat(MAX_LINE - 5));
        raw.0
            .get_mut()
            .write_all(long.as_bytes())
            .await
            .expect("send");
        let rest = raw.rest().await;
        assert!(rest.starts_with("500 "), "{rest:?}");
        assert_eq!(rest.lines().count(), 1, "{rest:?}");
    });
}

/// The data connection is taken only from the control connection's peer:
/// a connection from another address (127.0.0.2 on the loopback) that
/// races the client to the passive port is closed, the client's is used.
#[test]
fn the_data_connection_is_taken_only_from_the_control_peer() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_peer", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let addr = start(db).await;
        let mut raw = Raw::login(addr, &user, &pass).await;

        let port = epsv_port(&raw.ask("EPSV").await);
        let data_addr = SocketAddr::from(([127, 0, 0, 1], port));
        let stranger = TcpSocket::new_v4().expect("socket");
        stranger
            .bind("127.0.0.2:0".parse().expect("addr"))
            .expect("bind 127.0.0.2");
        let mut stranger = stranger.connect(data_addr).await.expect("connect");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut data = TcpStream::connect(data_addr).await.expect("connect");
        let reply = raw.ask("STOR peer.pdf").await;
        assert!(reply.starts_with("150 "), "{reply:?}");
        data.write_all(b"%PDF-1.4 peer").await.expect("data");
        data.shutdown().await.expect("shutdown");
        assert!(raw.line().await.starts_with("226 "));
        let mut byte = [0u8; 1];
        let closed = stranger.read(&mut byte).await;
        assert!(matches!(closed, Ok(0) | Err(_)), "the stranger was dropped");
        assert_eq!(
            std::fs::read(root.join("peer.pdf")).expect("stored"),
            b"%PDF-1.4 peer"
        );
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn list_lines_parse_as_unix_ls_lines() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_list", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let mut ftp = login(start(db).await, &user, &pass).await.expect("login");
        put(&mut ftp, "scan 1.pdf", b"%PDF-1.4 four")
            .await
            .expect("STOR");
        ftp.mkdir("batch").await.expect("MKD");

        let mut files: Vec<suppaftp::list::File> = ftp
            .list(None)
            .await
            .expect("LIST")
            .iter()
            .map(|line| line.parse().unwrap_or_else(|e| panic!("{line:?}: {e:?}")))
            .collect();
        files.sort_by(|a, b| a.name().cmp(b.name()));
        assert_eq!(files.len(), 2);
        assert!(files[0].is_directory() && files[0].name() == "batch");
        assert!(files[1].is_file() && files[1].name() == "scan 1.pdf");
        assert_eq!(files[1].size(), 13);
        let one = ftp.list(Some("-la scan 1.pdf")).await.expect("LIST a file");
        assert_eq!(one.len(), 1, "{one:?}");
        assert!(one[0].ends_with(" scan 1.pdf"), "{one:?}");
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn an_idle_connection_before_login_gets_421_and_is_closed() {
    runtime().block_on(async {
        let db = test_db().await;
        let addr = start_idle(db, limiter(), u64::MAX, 1).await;
        let mut raw = Raw::connect(addr).await;
        let rest = tokio::time::timeout(Duration::from_secs(10), raw.rest())
            .await
            .expect("closed by the idle timeout");
        assert!(rest.starts_with("421 "), "{rest:?}");
    });
}

/// A refused second session closes its connection: with the cap full but
/// for that connection, a new one is served again at once.
#[test]
fn a_refused_second_session_frees_its_place_in_the_cap() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_cap421", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let addr = start(db).await;
        let _first = Raw::login(addr, &user, &pass).await;
        let mut idle = Vec::new();
        for _ in 0..MAX_CONNECTIONS - 2 {
            idle.push(Raw::connect(addr).await);
        }
        let mut second = Raw::connect(addr).await;
        assert!(second.ask(&format!("USER {user}")).await.starts_with("331"));
        second.send(&format!("PASS {pass}")).await;
        let rest = second.rest().await;
        assert!(rest.starts_with("421 "), "{rest:?}");

        // Its place is free again (the server let go of it on close).
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let mut conn = BufReader::new(TcpStream::connect(addr).await.expect("connect"));
            let mut line = String::new();
            conn.read_line(&mut line).await.expect("greeting");
            if line.starts_with("220") {
                break;
            }
            assert!(line.starts_with("421"), "{line:?}");
            assert!(std::time::Instant::now() < deadline, "never freed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = std::fs::remove_dir_all(root);
    });
}

/// A refused command uses up the `PASV`: the data connection opened for a
/// `RETR` (`502`) never serves the next `STOR`, which needs a new `PASV`.
#[test]
fn a_refused_command_uses_up_the_passive_port() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_stale", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let addr = start(db).await;
        let mut raw = Raw::login(addr, &user, &pass).await;

        for refused in ["RETR a.pdf", "MLSD", "STOR", "RNTO"] {
            let stale = epsv_connect(&mut raw).await;
            let reply = raw.ask(refused).await;
            assert!(reply.starts_with("50"), "{refused}: {reply:?}");
            drop(stale);
            let reply = raw.ask("STOR stale.pdf").await;
            assert!(reply.starts_with("425 "), "after {refused}: {reply:?}");
        }
        let mut data = epsv_connect(&mut raw).await;
        assert!(raw.ask("STOR fresh.pdf").await.starts_with("150 "));
        data.write_all(b"%PDF-1.4 fresh").await.expect("data");
        data.shutdown().await.expect("shutdown");
        assert!(raw.line().await.starts_with("226 "));
        assert!(!root.join("stale.pdf").exists());
        let _ = std::fs::remove_dir_all(root);
    });
}

/// A transfer whose data connection never comes answers `425` after the
/// accept timeout and closes the passive listener: the session goes on and
/// the one passive port of the range is free for the next `EPSV`.
#[test]
fn a_data_connection_that_never_comes_times_out_with_425() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_accept", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let settings = FtpSettings {
            passive_ports: 42077..=42077,
            accept_timeout_secs: 1,
            ..settings()
        };
        let (addr, serve) = server(db, limiter(), settings).await;
        tokio::spawn(serve);
        let mut raw = Raw::login(addr, &user, &pass).await;

        assert_eq!(epsv_port(&raw.ask("EPSV").await), 42077);
        let started = std::time::Instant::now();
        let reply = tokio::time::timeout(Duration::from_secs(10), raw.ask("STOR late.pdf"))
            .await
            .expect("answered after the accept timeout");
        assert!(reply.starts_with("425 "), "{reply:?}");
        assert!(started.elapsed() >= Duration::from_millis(900));
        assert!(raw.ask("NOOP").await.starts_with("200 "));
        let mut data = epsv_connect(&mut raw).await;
        assert!(raw.ask("STOR late.pdf").await.starts_with("150 "));
        data.write_all(b"%PDF-1.4 late").await.expect("data");
        data.shutdown().await.expect("shutdown");
        assert!(raw.line().await.starts_with("226 "));
        assert_eq!(
            std::fs::read(root.join("late.pdf")).expect("stored"),
            b"%PDF-1.4 late"
        );
        let _ = std::fs::remove_dir_all(root);
    });
}

/// `MODE S`, `STRU F` and `ALLO` are accepted no-ops (RFC 1123 minimum)
/// that keep a pending `PASV`, other modes and structures `504`; `EPSV`
/// takes only the control connection's network protocol (RFC 2428).
#[test]
fn transfer_parameters_and_epsv_arguments() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_params", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let addr = start(db).await;
        let mut raw = Raw::login(addr, &user, &pass).await;

        let mut data = epsv_connect(&mut raw).await;
        for (line, code) in [
            ("MODE S", "200 "),
            ("mode s", "200 "),
            ("STRU F", "200 "),
            ("ALLO 1024", "202 "),
            ("ALLO 1024 R 512", "202 "),
            ("ALLO", "202 "),
            ("MODE B", "504 "),
            ("MODE C", "504 "),
            ("STRU R", "504 "),
            ("STRU P", "504 "),
        ] {
            let reply = raw.ask(line).await;
            assert!(reply.starts_with(code), "{line}: {reply:?}");
        }
        assert!(
            raw.ask("STOR kept.pdf").await.starts_with("150 "),
            "PASV kept"
        );
        data.write_all(b"%PDF-1.4 kept").await.expect("data");
        data.shutdown().await.expect("shutdown");
        assert!(raw.line().await.starts_with("226 "));
        assert!(raw.ask("MODE").await.starts_with("501 "));

        assert_eq!(
            raw.ask("EPSV 2").await,
            "522 Network protocol not supported, use (1)\r\n"
        );
        assert!(raw.ask("EPSV x").await.starts_with("501 "));
        let port = epsv_port(&raw.ask("EPSV 1").await);
        let mut data = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port)))
            .await
            .expect("data connection");
        assert!(raw.ask("STOR one.pdf").await.starts_with("150 "));
        data.write_all(b"%PDF-1.4 one").await.expect("data");
        data.shutdown().await.expect("shutdown");
        assert!(raw.line().await.starts_with("226 "));
        // A refused `EPSV` drops the pending one.
        let stale = epsv_connect(&mut raw).await;
        assert!(raw.ask("EPSV 2").await.starts_with("522 "));
        drop(stale);
        assert!(raw.ask("STOR stale.pdf").await.starts_with("425 "));
        assert!(raw.ask("EPSV ALL").await.starts_with("200 "));
        assert!(raw.ask("EPSV 1").await.starts_with("229 "));
        assert_eq!(
            std::fs::read(root.join("kept.pdf")).expect("kept"),
            b"%PDF-1.4 kept"
        );
        assert!(root.join("one.pdf").is_file() && !root.join("stale.pdf").exists());
        let _ = std::fs::remove_dir_all(root);
    });
}

/// A name with a control character (made outside ByteBurrow) is left out
/// of `LIST` and `NLST`: written unescaped, its `CRLF` would forge lines.
#[test]
fn names_with_control_characters_are_not_listed() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_ctrl_names", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        std::fs::write(root.join("evil\r\n-rw-r--r-- 1 ftp ftp 1 forged.pdf"), b"x")
            .expect("CRLF name");
        std::fs::write(root.join("tab\tname.pdf"), b"x").expect("tab name");
        std::fs::write(root.join("fine.pdf"), b"%PDF-1.4").expect("plain name");
        let mut ftp = login(start(db).await, &user, &pass).await.expect("login");

        let names = ftp.nlst(None).await.expect("NLST");
        assert_eq!(names, vec!["fine.pdf".to_owned()]);
        let lines = ftp.list(None).await.expect("LIST");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].ends_with(" fine.pdf"), "{lines:?}");
        let _ = std::fs::remove_dir_all(root);
    });
}
