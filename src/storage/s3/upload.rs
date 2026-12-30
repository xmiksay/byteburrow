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

use byteburrow_s3::{CompletedPart, S3Client};
use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt};
use sha2::{Digest, Sha256};
use std::io;
use std::sync::Arc;
use tokio::task::JoinSet;

use super::client::Client;
use crate::storage::SNIFF_LEN;

/// S3's smallest part (except the last) and its most parts per upload.
const MIN_PART: u64 = 5 * 1024 * 1024;
const MAX_PARTS: u64 = 10_000;
/// S3's largest object (5 TiB): a larger `MAX_UPLOAD_BYTES` is capped here,
/// so a body over it fails as too large (413) rather than at completion.
pub(crate) const MAX_OBJECT: u64 = 5 * 1024 * 1024 * 1024 * 1024;
/// The part that lets 10 000 of them hold [`MAX_OBJECT`] (about 524 MiB;
/// fits a 32-bit `usize`).
const MAX_PART: u64 = MAX_OBJECT.div_ceil(MAX_PARTS);
/// Parts uploaded concurrently.
const IN_FLIGHT: usize = 2;

/// Part size for a body of at most `max_bytes`: S3's 5 MiB minimum, larger
/// only when 10 000 parts would not hold `max_bytes`. Up to
/// `IN_FLIGHT + 1` parts are in memory at once, so the default 4 GiB
/// `MAX_UPLOAD_BYTES` uses 5 MiB parts and only a limit over about 48 GiB
/// makes them larger.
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
    key: String,
    pending: Pending,
}

enum Pending {
    Small(Bytes),
    Multipart(Upload),
}

/// A multipart upload, aborted on drop unless completed.
struct Upload {
    s3: Arc<dyn S3Client>,
    key: String,
    /// `None` once completed (or never created).
    id: Option<String>,
    parts: Vec<CompletedPart>,
    /// A completion was sent before: only then may a `NoSuchUpload` mean
    /// that one of them made the object.
    sent: bool,
}

impl Drop for Upload {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let (s3, key) = (self.s3.clone(), self.key.clone());
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(e) = s3.abort_multipart(&key, &id).await {
                    tracing::warn!(error = %e, "Aborting an S3 multipart upload failed");
                }
            });
        }
    }
}

impl Staged {
    /// Make the object visible at its key for a write that may `replace`
    /// an object or not. Without `replace` (`put_new`) it is completed with
    /// `If-None-Match: *` on top of the DB path lock the caller holds; that
    /// lock found no row, so an object the server still has at the key is
    /// one no entry claims (a cleanup that failed) and is replaced, as
    /// before #131 — logged. A server that does not implement the condition
    /// (501) gets the completion without it: the lock is the guarantee.
    pub(crate) async fn commit(&mut self, client: &Client, replace: bool) -> io::Result<()> {
        if replace {
            return self.finish(client, false).await;
        }
        match self.finish(client, true).await {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                tracing::warn!(key = %self.key,
                    "An S3 object no entry claims was at the key of a new file; replacing it");
                self.finish(client, false).await
            }
            Err(e) if s3_error(&e).is_some_and(|e| e.is_not_implemented()) => {
                tracing::warn!(key = %self.key, error = %e,
                    "The S3 server refused a conditional write; writing without the condition");
                self.finish(client, false).await
            }
            other => other,
        }
    }

    /// Make the object visible at its key: the single `PUT` of a small
    /// body, or the completion of the multipart upload. With
    /// `if_none_match` only when no object is at the key yet
    /// (`If-None-Match: *`): an `AlreadyExists` error otherwise, and the
    /// staged upload stays ready for another `finish`. Dropping it unfinished
    /// (or dropping this future mid-way) aborts a multipart upload.
    pub(crate) async fn finish(&mut self, client: &Client, if_none_match: bool) -> io::Result<()> {
        match &mut self.pending {
            Pending::Small(bytes) => Ok(client
                .s3()
                .put_object(&self.key, bytes.clone(), if_none_match)
                .await?),
            Pending::Multipart(upload) => {
                let id = upload
                    .id
                    .clone()
                    .ok_or_else(|| io::Error::other("upload already completed"))?;
                let s3 = client.s3();
                let sent_before = std::mem::replace(&mut upload.sent, true);
                match s3
                    .complete_multipart(&self.key, &id, &upload.parts, if_none_match)
                    .await
                {
                    Ok(()) => {}
                    // An earlier completion whose answer was lost made the
                    // upload the object (its replay may have answered 412
                    // first, sending `commit` here again unconditionally).
                    // Without an earlier completion the upload was aborted
                    // (a lifecycle rule, an operator): an error, whatever
                    // object is at the key.
                    Err(e)
                        if sent_before
                            && e.code() == "NoSuchUpload"
                            && s3
                                .head_object(&self.key)
                                .await
                                .is_ok_and(|m| m.size == self.size) =>
                    {
                        tracing::debug!(key = %self.key,
                            "S3 multipart upload completed by an earlier attempt");
                    }
                    Err(e) => return Err(e.into()),
                }
                upload.id = None;
                Ok(())
            }
        }
    }
}

/// The S3 error an `io::Error` of this module carries.
fn s3_error(e: &io::Error) -> Option<&byteburrow_s3::Error> {
    e.get_ref()?.downcast_ref()
}

/// Stream `body` towards `key`, hashing on the fly; over `max_bytes` it
/// fails with [`io::ErrorKind::FileTooLarge`]. Nothing is visible at `key`
/// until [`Staged::finish`].
pub(crate) async fn stage<S, B, E>(
    client: &Client,
    key: String,
    mut body: S,
    max_bytes: u64,
) -> io::Result<Staged>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let max_bytes = max_bytes.min(MAX_OBJECT);
    let part = part_size(max_bytes);
    let mut hasher = Sha256::new();
    let mut header = Vec::with_capacity(SNIFF_LEN as usize);
    let mut size: u64 = 0;
    let mut buf = BytesMut::new();
    let mut upload = Upload {
        s3: client.shared(),
        key: key.clone(),
        id: None,
        parts: Vec::new(),
        sent: false,
    };
    // Dropped on any early return: the running parts are cancelled (and
    // `upload` aborts the multipart upload).
    let mut in_flight: JoinSet<byteburrow_s3::Result<CompletedPart>> = JoinSet::new();
    let mut number = 0;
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
            if upload.id.is_none() {
                upload.id = Some(client.s3().create_multipart(&key).await?);
            }
            number += 1;
            spawn_part(&mut in_flight, &upload, number, buf.split_to(part).freeze())?;
            while in_flight.len() >= IN_FLIGHT {
                next_part(&mut in_flight, &mut upload).await?;
            }
        }
    }
    let pending = match upload.id {
        None => Pending::Small(buf.freeze()),
        Some(_) => {
            if !buf.is_empty() {
                spawn_part(&mut in_flight, &upload, number + 1, buf.freeze())?;
            }
            while !in_flight.is_empty() {
                next_part(&mut in_flight, &mut upload).await?;
            }
            upload.parts.sort_by_key(|p| p.number);
            Pending::Multipart(upload)
        }
    };
    Ok(Staged {
        hash: hasher.finalize().to_vec(),
        size,
        header,
        key,
        pending,
    })
}

/// Upload part `number` in its own task (it progresses while the body is
/// still arriving).
fn spawn_part(
    in_flight: &mut JoinSet<byteburrow_s3::Result<CompletedPart>>,
    upload: &Upload,
    number: u32,
    bytes: Bytes,
) -> io::Result<()> {
    let id = upload
        .id
        .clone()
        .ok_or_else(|| io::Error::other("no upload"))?;
    let (s3, key) = (upload.s3.clone(), upload.key.clone());
    let size = bytes.len() as u64;
    in_flight.spawn(async move {
        let etag = s3.upload_part(&key, &id, number, bytes).await?;
        Ok(CompletedPart { number, etag, size })
    });
    Ok(())
}

/// Wait for one part to finish; its failure (or panic) fails the upload.
async fn next_part(
    in_flight: &mut JoinSet<byteburrow_s3::Result<CompletedPart>>,
    upload: &mut Upload,
) -> io::Result<()> {
    match in_flight.join_next().await {
        Some(Ok(result)) => {
            upload.parts.push(result?);
            Ok(())
        }
        Some(Err(e)) => Err(io::Error::other(format!("S3 part upload task: {e}"))),
        None => Ok(()),
    }
}

/// Copy `from`, of `size` bytes (its row's), to `to` inside the bucket
/// (server side, any size; no `HeadObject` first).
pub(crate) async fn copy(client: &Client, from: &str, to: &str, size: i64) -> io::Result<()> {
    let size = u64::try_from(size).unwrap_or_default();
    Ok(byteburrow_s3::copy_sized(client.s3(), from, to, size).await?)
}

/// Delete `keys` (absent ones are fine), in bulk requests.
pub(crate) async fn delete_all(client: &Client, keys: Vec<String>) -> io::Result<()> {
    Ok(byteburrow_s3::delete_many(client.s3(), &keys).await?)
}

#[cfg(test)]
mod tests;
