//! An in-process FTP drop server on an ephemeral port (#96) and a real FTP
//! client (suppaftp) to drive it.

use byteburrow::entity::{storage, user};
use byteburrow::ftp::{FtpSettings, credential};
use byteburrow::web::rate_limit::RateLimiter;
use sea_orm::DatabaseConnection;
use secrecy::ExposeSecret;
use std::net::SocketAddr;
use std::time::Duration;
use suppaftp::tokio::AsyncFtpStream;

/// Failed logins each test server tolerates per bucket and window.
pub const MAX_FAILURES: u32 = 3;

/// Start an FTP server with its own failure limiter (the suites share the
/// 127.0.0.1 bucket otherwise) and return its control address.
pub async fn start(db: &DatabaseConnection) -> SocketAddr {
    let limiter: &'static RateLimiter = Box::leak(Box::new(RateLimiter::new(
        MAX_FAILURES,
        Duration::from_secs(60),
    )));
    start_with(db, limiter, u64::MAX).await
}

pub async fn start_with(
    db: &DatabaseConnection,
    limiter: &'static RateLimiter,
    max_upload_bytes: u64,
) -> SocketAddr {
    start_idle(
        db,
        limiter,
        max_upload_bytes,
        byteburrow::ftp::IDLE_SESSION_TIMEOUT_SECS,
    )
    .await
}

/// [`start_with`] whose idle control connections close after
/// `idle_timeout_secs`.
pub async fn start_idle(
    db: &DatabaseConnection,
    limiter: &'static RateLimiter,
    max_upload_bytes: u64,
    idle_timeout_secs: u64,
) -> SocketAddr {
    let settings = FtpSettings {
        max_upload_bytes,
        idle_timeout_secs,
        ..settings()
    };
    let (addr, server) = server(db, limiter, settings).await;
    tokio::spawn(server);
    addr
}

/// The production settings, on the test passive port range.
pub fn settings() -> FtpSettings {
    FtpSettings {
        passive_ports: 41000..=41999,
        passive_host: None,
        max_upload_bytes: u64::MAX,
        idle_timeout_secs: byteburrow::ftp::IDLE_SESSION_TIMEOUT_SECS,
        accept_timeout_secs: byteburrow::ftp::PASSIVE_ACCEPT_TIMEOUT_SECS,
    }
}

/// An FTP server with `settings` on an ephemeral port: its control address
/// and the future that runs it (for the caller to spawn).
pub async fn server(
    db: &DatabaseConnection,
    limiter: &'static RateLimiter,
    settings: FtpSettings,
) -> (SocketAddr, impl Future<Output = anyhow::Result<()>> + use<>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind FTP");
    let addr = listener.local_addr().expect("FTP addr");
    let server = byteburrow::ftp::serve(listener, settings, db.clone(), limiter);
    (addr, server)
}

/// A drop of `owner` on `folder` of `stor`: (FTP username, password).
pub async fn make_drop(
    db: &DatabaseConnection,
    owner: &user::Model,
    stor: &storage::Model,
    folder: &str,
) -> (String, String) {
    let name = format!("d{}", crate::common::uniq()).replace('_', "-");
    let (row, password) = credential::create(db, owner.id, stor.id, folder, &name)
        .await
        .expect("create FTP drop");
    (row.name, password.expose_secret().to_string())
}

/// Connect and log in.
pub async fn login(
    addr: SocketAddr,
    user: &str,
    password: &str,
) -> suppaftp::FtpResult<AsyncFtpStream> {
    let mut ftp = AsyncFtpStream::connect(addr).await?;
    ftp.login(user, password).await?;
    ftp.transfer_type(suppaftp::types::FileType::Binary).await?;
    Ok(ftp)
}

/// `STOR name` with `data`.
pub async fn put(ftp: &mut AsyncFtpStream, name: &str, data: &[u8]) -> suppaftp::FtpResult<u64> {
    let mut reader = data;
    ftp.put_file(name, &mut reader).await
}

/// The reply code of a failed command.
pub fn code<T>(res: suppaftp::FtpResult<T>) -> u32 {
    match res {
        Err(suppaftp::FtpError::UnexpectedResponse(r)) => r.status.code(),
        Err(other) => panic!("expected a refusal, got {other:?}"),
        Ok(_) => panic!("expected a refusal, got success"),
    }
}

/// `RETR name`: the bytes, or the refusal that ends the transfer.
pub async fn retr(ftp: &mut AsyncFtpStream, name: &str) -> suppaftp::FtpResult<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut stream = ftp.retr_as_stream(name).await?;
    let mut data = Vec::new();
    stream
        .read_to_end(&mut data)
        .await
        .map_err(suppaftp::FtpError::ConnectionError)?;
    stream.finish().await?;
    Ok(data)
}

/// [`login`], retried for up to 10 s while the drop's previous session is
/// still ending (#129: one session per drop; the server frees the slot once
/// the connection is gone, a moment after the client let go).
pub async fn login_eventually(addr: SocketAddr, user: &str, password: &str) -> AsyncFtpStream {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match login(addr, user, password).await {
            Ok(ftp) => return ftp,
            Err(e) => assert!(
                std::time::Instant::now() < deadline,
                "the drop's session slot was never freed: {e:?}"
            ),
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
