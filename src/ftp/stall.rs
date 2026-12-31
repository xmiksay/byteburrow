//! A stalled upload ends (#129): libunftp puts no timeout on a running
//! `STOR` and skips the idle timeout while a transfer is busy, so a client
//! that vanished mid-upload without a FIN or RST (a scanner losing power or
//! Wi-Fi) would hold its session — and the drop's one session slot —
//! forever. [`Stalled`] fails the upload's reader once no byte arrived for
//! the limit; the write path then drops its temp file, the transfer ends
//! and the idle timeout closes the session.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, ReadBuf};
use tokio::time::{Instant, Sleep};

/// `inner`, failing with [`io::ErrorKind::TimedOut`] once a read waited
/// `limit` without progress.
pub struct Stalled<R> {
    inner: R,
    limit: Duration,
    timer: Pin<Box<Sleep>>,
}

impl<R> Stalled<R> {
    pub fn new(inner: R, limit: Duration) -> Self {
        Self {
            inner,
            limit,
            timer: Box::pin(tokio::time::sleep(limit)),
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for Stalled<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(done) => {
                let next = Instant::now() + this.limit;
                this.timer.as_mut().reset(next);
                Poll::Ready(done)
            }
            Poll::Pending => match this.timer.as_mut().poll(cx) {
                Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "FTP upload stalled",
                ))),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Generous against a loaded test machine; the slow writer pauses a
    /// quarter of it per byte, twice the limit in all.
    const LIMIT: Duration = Duration::from_secs(1);

    #[tokio::test]
    async fn a_stalled_read_times_out() {
        let (mut tx, rx) = tokio::io::duplex(64);
        tx.write_all(b"part").await.expect("write");
        let mut reader = Stalled::new(rx, LIMIT);
        let mut buf = [0u8; 4];
        reader.read_exact(&mut buf).await.expect("the first part");
        let err = reader.read_u8().await.expect_err("stalled");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        drop(tx);
    }

    #[tokio::test]
    async fn a_slow_but_moving_upload_is_not_stalled() {
        let (mut tx, rx) = tokio::io::duplex(64);
        let writer = tokio::spawn(async move {
            for _ in 0..8 {
                tokio::time::sleep(LIMIT / 4).await;
                tx.write_all(b"x").await.expect("write");
            }
        });
        let mut data = Vec::new();
        Stalled::new(rx, LIMIT)
            .read_to_end(&mut data)
            .await
            .expect("every byte within the limit of the previous one");
        assert_eq!(data, b"xxxxxxxx");
        writer.await.expect("writer");
    }
}
