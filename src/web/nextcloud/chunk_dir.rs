//! On-disk state of chunked upload v2 (ADR 0017): one directory per upload,
//! `.byteburrow-upload-nc-{user id}-{upload id}`, in the **root of the
//! target storage** (the `Destination` the app sends with `MKCOL` names
//! it), so chunks land on the storage's disk — never in memory, never in a
//! RAM-backed `/tmp` — and assembly reads them from the same disk. The name
//! starts with the write path's temp prefix, so the reconcilers (inotify,
//! scan) skip it and listings hide it; a directory untouched for 24 h is
//! stale and swept ([`sweep_stale`], also the scan's temp sweep).

use axum::body::{Body, Bytes};
use futures_util::{Stream, StreamExt, TryStreamExt};
use sea_orm::{DatabaseConnection, DbErr, EntityTrait};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::SystemTime;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::entity::storage;
use crate::storage::{TMP_PREFIX, is_stale};

/// Name prefix of an upload directory (starts with [`TMP_PREFIX`]).
pub fn dir_prefix() -> String {
    format!("{TMP_PREFIX}nc-")
}

/// The file in an upload directory that records the `OC-Total-Length`
/// announced with the chunks.
const TOTAL_LENGTH: &str = ".total-length";

/// Read size of the assembly stream: what one chunk of it holds in memory.
pub const READ_CHUNK: usize = 64 * 1024;

/// An upload id: what the clients send (an MD5 hex, `web-file-upload-…`).
pub fn valid_id(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A chunk name: a number (the Android app pads it to six digits).
pub fn valid_chunk(name: &str) -> bool {
    (1..=10).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_digit())
}

/// Where the upload `id` of `user_id` lives in `storage`.
pub fn dir_in(storage: &storage::Model, user_id: Uuid, id: &str) -> PathBuf {
    Path::new(&storage.path).join(format!("{}{user_id}-{id}", dir_prefix()))
}

/// Every existing directory of upload `id` of `user_id`, newest first (one,
/// normally: `MKCOL` removes the others).
pub async fn find(
    db: &DatabaseConnection,
    user_id: Uuid,
    id: &str,
) -> Result<Vec<(storage::Model, PathBuf)>, DbErr> {
    let mut found = Vec::new();
    for s in storage::Entity::find().all(db).await? {
        let dir = dir_in(&s, user_id, id);
        if let Ok(meta) = fs::metadata(&dir).await
            && meta.is_dir()
        {
            found.push((meta.modified().ok(), s, dir));
        }
    }
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    Ok(found.into_iter().map(|(_, s, d)| (s, d)).collect())
}

/// One stored chunk.
#[derive(Debug, Clone)]
pub struct Chunk {
    pub number: u64,
    pub name: String,
    pub size: u64,
    pub modified: SystemTime,
    pub path: PathBuf,
}

/// The complete chunks in `dir`, in number order (in-flight parts are
/// dot-named and skipped).
pub async fn chunks(dir: &Path) -> io::Result<Vec<Chunk>> {
    let mut out = Vec::new();
    let mut rd = fs::read_dir(dir).await?;
    while let Some(e) = rd.next_entry().await? {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(number) = name.parse::<u64>() else {
            continue;
        };
        if !valid_chunk(&name) {
            continue;
        }
        let meta = e.metadata().await?;
        if meta.is_file() {
            out.push(Chunk {
                number,
                size: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                path: e.path(),
                name,
            });
        }
    }
    out.sort_by_key(|c| c.number);
    Ok(out)
}

/// Stream `body` into the chunk `name` of `dir` — through a dot-named part
/// file renamed into place, so a broken upload never looks complete.
/// Memory use is one body frame. Over `limit` bytes it fails with
/// [`io::ErrorKind::FileTooLarge`]. Returns the bytes written.
pub async fn write_chunk(dir: &Path, name: &str, body: Body, limit: u64) -> io::Result<u64> {
    let part = dir.join(format!(".{name}.part-{}", Uuid::new_v4()));
    let result = write_part(&part, body, limit).await;
    match result {
        Ok(written) => {
            fs::rename(&part, dir.join(name)).await?;
            Ok(written)
        }
        Err(e) => {
            let _ = fs::remove_file(&part).await;
            Err(e)
        }
    }
}

async fn write_part(part: &Path, body: Body, limit: u64) -> io::Result<u64> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part)
        .await?;
    let mut stream = body.into_data_stream();
    let mut written: u64 = 0;
    while let Some(frame) = stream.next().await {
        let frame = frame.map_err(io::Error::other)?;
        written = written.saturating_add(frame.len() as u64);
        if written > limit {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("upload exceeds {limit} bytes"),
            ));
        }
        file.write_all(&frame).await?;
    }
    file.sync_all().await?;
    Ok(written)
}

/// Record the announced total length.
pub async fn set_total(dir: &Path, total: u64) -> io::Result<()> {
    fs::write(dir.join(TOTAL_LENGTH), total.to_string()).await
}

/// The announced total length, if any chunk carried one.
pub async fn total(dir: &Path) -> Option<u64> {
    let s = fs::read_to_string(dir.join(TOTAL_LENGTH)).await.ok()?;
    s.trim().parse().ok()
}

/// The chunks' bytes in order as one stream, read [`READ_CHUNK`] at a time:
/// the assembly feeds it to `Storage::put`, which hashes while writing.
pub fn concat(paths: Vec<PathBuf>) -> Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>> {
    Box::pin(
        futures_util::stream::iter(paths)
            .then(|p| async move {
                fs::File::open(p)
                    .await
                    .map(|f| ReaderStream::with_capacity(f, READ_CHUNK))
            })
            .try_flatten(),
    )
}

/// Remove the upload directories in every storage root that were not
/// touched for 24 h; returns how many. A storage root that cannot be read is
/// skipped (logged).
pub async fn sweep_stale(db: &DatabaseConnection, now: SystemTime) -> Result<usize, DbErr> {
    let prefix = dir_prefix();
    let mut removed = 0;
    for s in storage::Entity::find().all(db).await? {
        let mut rd = match fs::read_dir(&s.path).await {
            Ok(rd) => rd,
            Err(e) => {
                tracing::warn!(storage = %s.id, error = %e, "cannot sweep upload directories");
                continue;
            }
        };
        while let Ok(Some(e)) = rd.next_entry().await {
            if !e.file_name().to_string_lossy().starts_with(&prefix) {
                continue;
            }
            let stale = e
                .metadata()
                .await
                .ok()
                .filter(|m| m.is_dir())
                .and_then(|m| m.modified().ok())
                .is_some_and(|m| is_stale(m, now));
            if stale {
                tracing::info!(path = %e.path().display(), "Removing stale chunked upload");
                if fs::remove_dir_all(e.path()).await.is_ok() {
                    removed += 1;
                }
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
#[path = "chunk_dir_tests.rs"]
mod tests;
