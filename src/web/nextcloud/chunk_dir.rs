//! On-disk state of chunked upload v2 (ADR 0017): one directory per upload,
//! `.byteburrow-upload-nc-{user id}-{upload id}`, in the **root of the
//! target storage** (the `Destination` the app sends with `MKCOL` names
//! it), so chunks land on the storage's disk — never in memory, never in a
//! RAM-backed `/tmp` — and assembly reads them from the same disk. The name
//! starts with the write path's temp prefix, so the reconcilers (inotify,
//! scan) skip it and listings hide it; a directory untouched for 24 h is
//! stale and swept ([`sweep_stale`]: at `serve` startup, at most hourly on
//! `MKCOL`, and by the scan's temp sweep).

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
use crate::storage::{TMP_PREFIX, TempGuard, is_stale};

/// Name prefix of an upload directory (starts with [`TMP_PREFIX`]).
pub fn dir_prefix() -> String {
    format!("{TMP_PREFIX}nc-")
}

/// The file in an upload directory that records the `OC-Total-Length`
/// announced with the chunks.
const TOTAL_LENGTH: &str = ".total-length";

/// Read size of the assembly stream: what one chunk of it holds in memory.
pub const READ_CHUNK: usize = 64 * 1024;

/// Most chunked uploads one user may have pending at once (across
/// storages): each may hold up to `MAX_UPLOAD_BYTES` until it is assembled,
/// cancelled or swept, so their number bounds the disk they can fill.
pub const MAX_PENDING: usize = 8;

/// An upload id: what the clients send (an MD5 hex, `web-file-upload-…`).
pub fn valid_id(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Most chunks one upload may hold, and the highest chunk number — as
/// Nextcloud allows (1..=10000).
pub const MAX_CHUNKS: u64 = 10_000;

/// Longest chunk name: a number padded with zeros (the Android app pads it
/// to six digits).
const MAX_CHUNK_NAME: usize = 10;

/// A chunk name: a number in `1..=MAX_CHUNKS`, possibly zero-padded.
pub fn valid_chunk(name: &str) -> bool {
    (1..=MAX_CHUNK_NAME).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_digit())
        && name
            .parse::<u64>()
            .is_ok_and(|n| (1..=MAX_CHUNKS).contains(&n))
}

/// Whether one more chunk numbered `number` fits beside `stored`: a re-sent
/// number replaces its chunk, any other must stay under [`MAX_CHUNKS`].
pub fn admits(stored: &[Chunk], number: u64) -> bool {
    stored.iter().filter(|c| c.number != number).count() < MAX_CHUNKS as usize
}

/// Every name chunk `number` may be stored under: its zero-paddings up to
/// [`MAX_CHUNK_NAME`] digits (`1`, `01`, … `0000000001`).
fn spellings(number: u64) -> impl Iterator<Item = String> {
    let digits = number.to_string().len();
    (digits..=MAX_CHUNK_NAME).map(move |width| format!("{number:0width$}"))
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

/// How many uploads of `user_id` other than `id` are pending, in every
/// storage root (an unreadable root counts none). Reads every storage root
/// on each `MKCOL` — accepted for now: storages are few and `MKCOL` comes
/// once per upload, not per chunk.
pub async fn pending_others(
    db: &DatabaseConnection,
    user_id: Uuid,
    id: &str,
) -> Result<usize, DbErr> {
    let prefix = format!("{}{user_id}-", dir_prefix());
    let mut count = 0;
    for s in storage::Entity::find().all(db).await? {
        let Ok(mut rd) = fs::read_dir(&s.path).await else {
            continue;
        };
        while let Ok(Some(e)) = rd.next_entry().await {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.strip_prefix(&prefix).is_some_and(|rest| rest != id)
                && e.file_type().await.is_ok_and(|t| t.is_dir())
            {
                count += 1;
            }
        }
    }
    Ok(count)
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
/// file renamed into place, so a broken upload never looks complete; the
/// part is removed when the write fails or its future is dropped (the phone
/// lost its connection mid-chunk). Memory use is one body frame. Over
/// `limit` bytes it fails with [`io::ErrorKind::FileTooLarge`]. A chunk of
/// the same number under another spelling (`1` for `000001`) is replaced,
/// so a re-sent chunk is never assembled twice. Returns the bytes written.
pub async fn write_chunk(dir: &Path, name: &str, body: Body, limit: u64) -> io::Result<u64> {
    let mut part = TempGuard::new(dir.join(format!(".{name}.part-{}", Uuid::new_v4())));
    let written = write_part(part.path(), body, limit).await?;
    fs::rename(part.path(), dir.join(name)).await?;
    part.disarm();
    // The few other spellings are removed by name: no second listing of a
    // directory that may hold thousands of chunks.
    let number = name.parse::<u64>().map_err(io::Error::other)?;
    for other in spellings(number).filter(|s| s != name) {
        match fs::remove_file(dir.join(other)).await {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(written)
}

/// Mark the upload directory as in use now, so a sweep running meanwhile
/// does not take it for stale (an upload resumed after 24 h).
pub async fn touch(dir: &Path) -> io::Result<()> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || std::fs::File::open(dir)?.set_modified(SystemTime::now()))
        .await
        .map_err(io::Error::other)?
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
/// the assembly feeds it to `Storage::put`, which hashes while writing. The
/// stream must hold exactly `expected` bytes — the total the chunks were
/// checked against — else it ends with [`io::ErrorKind::InvalidData`], so a
/// chunk replaced during the assembly fails it instead of committing a file
/// of another size.
pub fn concat(
    paths: Vec<PathBuf>,
    expected: u64,
) -> Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>> {
    let bytes = futures_util::stream::iter(paths)
        .then(|p| async move {
            fs::File::open(p)
                .await
                .map(|f| ReaderStream::with_capacity(f, READ_CHUNK))
        })
        .try_flatten();
    let changed = move |n: u64| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the chunks hold {n} bytes, not the {expected} checked"),
        )
    };
    // State: the byte stream, the bytes seen, whether it ended (an error
    // is the last item).
    let state = (Box::pin(bytes), 0u64, false);
    Box::pin(futures_util::stream::unfold(
        state,
        move |(mut bytes, mut seen, done)| async move {
            if done {
                return None;
            }
            let item = match bytes.next().await {
                Some(Ok(frame)) => {
                    seen += frame.len() as u64;
                    if seen > expected {
                        Err(changed(seen))
                    } else {
                        Ok(frame)
                    }
                }
                Some(Err(e)) => Err(e),
                None if seen != expected => Err(changed(seen)),
                None => return None,
            };
            let done = item.is_err();
            Some((item, (bytes, seen, done)))
        },
    ))
}

/// Run [`sweep_stale`] in the background (at `serve` startup and, at most
/// hourly, on `MKCOL`), logging a failure.
pub fn spawn_sweep(db: DatabaseConnection) {
    tokio::spawn(async move {
        match sweep_stale(&db, SystemTime::now()).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(removed = n, "Swept stale chunked uploads"),
            Err(e) => tracing::warn!(error = %e, "Sweeping stale uploads failed"),
        }
    });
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
