//! Streaming an upload into S3 while hashing it (ADR 0021 decision 5): no
//! local temp file. A body that fits in one part is held and sent as one
//! `PUT` when the caller [`Staged::finish`]es; a larger one goes into a
//! multipart upload as it arrives — at most [`IN_FLIGHT`] parts at once, so
//! memory stays at a few parts — whose *completion* (the object appearing
//! at its key) is likewise left to `finish`. Until then the upload is
//! invisible; dropping a [`Staged`] or failing anywhere aborts it.
//!
//! Each part is its own Tokio task: it progresses while the body is still
//! arriving. A part future polled only between body chunks would stall on
//! a slow client and fail on the client's read timeout although S3 had
//! answered.

use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt};
use object_store::path::Path as ObjectPath;
use object_store::{MultipartUpload, ObjectStore, ObjectStoreExt, PutPayload};
use sha2::{Digest, Sha256};
use std::io;
use tokio::task::JoinSet;

use super::client::{Client, io_err};
use crate::storage::SNIFF_LEN;

/// S3's smallest part (except the last) and its most parts per upload.
const MIN_PART: u64 = 5 * 1024 * 1024;
const MAX_PARTS: u64 = 10_000;
/// Largest part used: what one part may hold in memory.
const MAX_PART: u64 = 64 * 1024 * 1024;
/// Parts uploaded concurrently.
const IN_FLIGHT: usize = 2;
/// Largest object one `CopyObject` copies — and so the largest file an S3
/// storage takes: rename, move and copy must work on every file it holds.
pub(crate) const MAX_OBJECT: u64 = 5 * 1024 * 1024 * 1024;

/// Part size for a body of at most `max_bytes`: S3's 5 MiB minimum, larger
/// only when 10 000 parts would not hold `max_bytes`.
pub(crate) fn part_size(max_bytes: u64) -> usize {
    let needed = max_bytes.div_ceil(MAX_PARTS);
    needed.clamp(MIN_PART, MAX_PART) as usize
}

/// An upload whose bytes are with S3 (or, small, still in memory) but not
/// yet visible at its key.
pub(crate) struct Staged {
    pub hash: Vec<u8>,
    pub size: u64,
    /// The first [`SNIFF_LEN`] bytes, for content-type detection.
    pub header: Vec<u8>,
    location: ObjectPath,
    pending: Pending,
}

enum Pending {
    Small(Bytes),
    Multipart(Upload),
}

/// A multipart upload aborted on drop unless completed.
struct Upload(Option<Box<dyn MultipartUpload>>);

impl Drop for Upload {
    fn drop(&mut self) {
        let Some(mut upload) = self.0.take() else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(e) = upload.abort().await {
                    tracing::warn!(error = %e, "Aborting an S3 multipart upload failed");
                }
            });
        }
    }
}

impl Staged {
    /// Make the object visible at its key: the single `PUT` of a small
    /// body, or the completion of the multipart upload (aborted when that
    /// fails).
    pub(crate) async fn finish(self, client: &Client) -> io::Result<()> {
        match self.pending {
            Pending::Small(bytes) => client
                .store()
                .put(&self.location, PutPayload::from(bytes))
                .await
                .map(drop)
                .map_err(io_err),
            // The guard keeps the upload until it completed: a failure, or
            // this future dropped mid-way, aborts it.
            Pending::Multipart(mut guard) => {
                let upload = guard
                    .0
                    .as_mut()
                    .ok_or_else(|| io::Error::other("no upload"))?;
                upload.complete().await.map_err(io_err)?;
                guard.0 = None;
                Ok(())
            }
        }
    }
}

/// Stream `body` towards `location`, hashing on the fly; over `max_bytes` it
/// fails with [`io::ErrorKind::FileTooLarge`]. Nothing is visible at
/// `location` until [`Staged::finish`].
pub(crate) async fn stage<S, B, E>(
    client: &Client,
    location: ObjectPath,
    mut body: S,
    max_bytes: u64,
) -> io::Result<Staged>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let part = part_size(max_bytes);
    let mut hasher = Sha256::new();
    let mut header = Vec::with_capacity(SNIFF_LEN as usize);
    let mut size: u64 = 0;
    let mut buf = BytesMut::new();
    let mut upload = Upload(None);
    // Dropped on any early return: the running parts are cancelled (and
    // `upload` aborts the multipart upload).
    let mut in_flight: JoinSet<object_store::Result<()>> = JoinSet::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(io::Error::other)?;
        let chunk = chunk.as_ref();
        size = size.saturating_add(chunk.len() as u64);
        if size > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("upload exceeds {max_bytes} bytes"),
            ));
        }
        hasher.update(chunk);
        let room = (SNIFF_LEN as usize).saturating_sub(header.len());
        header.extend_from_slice(&chunk[..room.min(chunk.len())]);
        buf.extend_from_slice(chunk);
        while buf.len() >= part {
            let bytes = buf.split_to(part).freeze();
            if upload.0.is_none() {
                upload.0 = Some(
                    client
                        .store()
                        .put_multipart(&location)
                        .await
                        .map_err(io_err)?,
                );
            }
            let up = upload
                .0
                .as_mut()
                .ok_or_else(|| io::Error::other("no upload"))?;
            in_flight.spawn(up.put_part(PutPayload::from(bytes)));
            while in_flight.len() >= IN_FLIGHT {
                next_part(&mut in_flight).await?;
            }
        }
    }
    let pending = match upload.0.as_mut() {
        None => Pending::Small(buf.freeze()),
        Some(up) => {
            if !buf.is_empty() {
                in_flight.spawn(up.put_part(PutPayload::from(buf.freeze())));
            }
            while !in_flight.is_empty() {
                next_part(&mut in_flight).await?;
            }
            Pending::Multipart(upload)
        }
    };
    Ok(Staged {
        hash: hasher.finalize().to_vec(),
        size,
        header,
        location,
        pending,
    })
}

/// Wait for one part to finish; its failure (or panic) fails the upload.
async fn next_part(in_flight: &mut JoinSet<object_store::Result<()>>) -> io::Result<()> {
    match in_flight.join_next().await {
        Some(Ok(result)) => result.map_err(io_err),
        Some(Err(e)) => Err(io::Error::other(format!("S3 part upload task: {e}"))),
        None => Ok(()),
    }
}

/// Copy `from` to `to` inside the bucket (server side).
pub(crate) async fn copy(client: &Client, from: &ObjectPath, to: &ObjectPath) -> io::Result<()> {
    client.store().copy(from, to).await.map_err(io_err)
}

/// Delete `locations` (absent ones are fine), in bulk requests.
pub(crate) async fn delete_all(client: &Client, locations: Vec<ObjectPath>) -> io::Result<()> {
    if locations.is_empty() {
        return Ok(());
    }
    let stream = futures_util::stream::iter(locations.into_iter().map(Ok)).boxed();
    let mut results = client.store().delete_stream(stream);
    while let Some(result) = results.next().await {
        match result {
            Ok(_) => {}
            Err(object_store::Error::NotFound { .. }) => {}
            Err(e) => return Err(io_err(e)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_are_five_mib_unless_ten_thousand_would_not_hold_the_cap() {
        assert_eq!(part_size(0), 5 * 1024 * 1024);
        assert_eq!(part_size(4 * 1024 * 1024 * 1024), 5 * 1024 * 1024);
        let big = 100 * 1024 * 1024 * 1024u64;
        let p = part_size(big) as u64;
        assert!(p * MAX_PARTS >= big && p > MIN_PART);
        assert_eq!(part_size(u64::MAX), MAX_PART as usize);
    }
}
