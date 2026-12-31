//! A stalled upload ends (#129): the control connection reads no command
//! while a `STOR` runs, so its idle timeout does not apply, and a client
//! that vanished mid-upload without a FIN or RST (a scanner losing power or
//! Wi-Fi) would hold its session — and the drop's one session slot —
//! forever. [`Stalled`] fails the upload's reader once no byte arrived for
//! the limit; the write path then drops its temp file, the transfer ends
//! and the idle timeout closes the session. Only time spent waiting for the
//! client counts: while the write path is busy with the last chunk (an S3
//! part upload, a DB wait) the reader is not polled, and that is no stall.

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
    /// The inner reader returned `Pending` since its last `Ready`: the
    /// timer runs. Set on the first `Pending`, so time between reads the
    /// caller spent elsewhere is never counted.
    waiting: bool,
}

impl<R> Stalled<R> {
    pub fn new(inner: R, limit: Duration) -> Self {
        Self {
            inner,
            limit,
            timer: Box::pin(tokio::time::sleep(limit)),
            waiting: false,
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
                this.waiting = false;
                Poll::Ready(done)
            }
            Poll::Pending => {
                if !this.waiting {
                    this.waiting = true;
                    let deadline = Instant::now() + this.limit;
                    this.timer.as_mut().reset(deadline);
                }
                match this.timer.as_mut().poll(cx) {
                    Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "FTP upload stalled",
                    ))),
                    Poll::Pending => Poll::Pending,
                }
            }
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

    /// The write path busy with the previous chunk for longer than the
    /// limit (the reader not polled) is no stall: the next read waits
    /// afresh.
    #[tokio::test]
    async fn time_the_reader_is_not_polled_does_not_count() {
        let (mut tx, rx) = tokio::io::duplex(64);
        tx.write_all(b"a").await.expect("write");
        let mut reader = Stalled::new(rx, LIMIT);
        assert_eq!(reader.read_u8().await.expect("first byte"), b'a');
        // A read that waited a moment, then got its byte.
        let late = tokio::spawn(async move {
            tokio::time::sleep(LIMIT / 4).await;
            tx.write_all(b"b").await.expect("write");
            tx
        });
        assert_eq!(reader.read_u8().await.expect("second byte"), b'b');
        let mut tx = late.await.expect("writer");

        tokio::time::sleep(LIMIT * 3 / 2).await; // busy writing, not polling
        let writer = tokio::spawn(async move {
            tokio::time::sleep(LIMIT / 4).await;
            tx.write_all(b"c").await.expect("write");
            tx
        });
        assert_eq!(reader.read_u8().await.expect("not stalled"), b'c');
        drop(writer.await.expect("writer"));
    }
}
