//! The upload directory of a chunked upload on an **S3 storage** (ADR 0021
//! decision 6): the same name as on disk, as a hidden key prefix in the
//! storage's bucket — `<prefix>/.byteburrow-upload-nc-{user}-{id}/` —
//! holding the chunk objects, `.total-length` and `.created` (whose
//! `Last-Modified` is the directory's age for the sweep; rewritten after
//! every chunk, as a new chunk file bumps a directory's mtime on disk). Chunks are staged
//! like any upload (multipart, never local disk) and become visible only
//! when complete, so no part naming is needed. No `entry` row points here:
//! the prefix is invisible to every door.

use axum::body::{Body, Bytes};
use futures_util::{Stream, StreamExt, TryStreamExt};
use object_store::path::Path as ObjectPath;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

use super::chunk_dir::{Chunk, TOTAL_LENGTH, dir_prefix, spellings, valid_chunk};
use crate::storage::s3::{Client, delete_all, io_err, stage};
use crate::storage::{Storage, is_stale};

/// The object whose `Last-Modified` dates the upload directory.
const CREATED: &str = ".created";

/// How long an S3 storage whose bucket did not answer is left out of the
/// every-storage lookups (`chunk_store::find`, `pending_others`,
/// `sweep_stale`), so a dead endpoint does not add its connect timeout and
/// retries to every `MKCOL` and chunk of uploads that target other storages.
const UNREACHABLE_FOR: Duration = Duration::from_secs(60);

static UNREACHABLE: LazyLock<Mutex<HashMap<Uuid, Instant>>> = LazyLock::new(Default::default);

/// Whether S3 storage `id` is worth asking (no failure within
/// [`UNREACHABLE_FOR`]).
pub fn reachable(id: Uuid) -> bool {
    let Ok(mut map) = UNREACHABLE.lock() else {
        return true;
    };
    map.retain(|_, at| at.elapsed() < UNREACHABLE_FOR);
    !map.contains_key(&id)
}

fn mark_unreachable(id: Uuid, error: &dyn std::fmt::Display) {
    tracing::warn!(storage = %id, error = %error,
        "S3 storage did not answer; skipped by chunked-upload lookups for a minute");
    if let Ok(mut map) = UNREACHABLE.lock() {
        map.insert(id, Instant::now());
    }
}

/// One upload directory in an S3 storage.
#[derive(Debug, Clone)]
pub struct S3Dir {
    pub storage: Storage,
    /// Storage-relative name (`.byteburrow-upload-nc-{user}-{id}`).
    pub rel: String,
}

impl S3Dir {
    fn client(&self) -> io::Result<&Client> {
        self.storage.s3_client()
    }

    fn key(&self, name: &str) -> io::Result<ObjectPath> {
        Ok(self.client()?.path(&format!("{}/{name}", self.rel)))
    }

    /// When the directory was created or last touched; `None` when it does
    /// not exist.
    pub async fn modified(&self) -> Option<SystemTime> {
        let client = self.client().ok()?;
        match client.store().head(&self.key(CREATED).ok()?).await {
            Ok(meta) => Some(meta.last_modified.into()),
            Err(object_store::Error::NotFound { .. }) => None,
            Err(e) => {
                mark_unreachable(self.storage.model.id, &e);
                None
            }
        }
    }

    /// Create (or, existing, touch) the directory; whether it was new.
    pub async fn create(&self) -> io::Result<bool> {
        let existed = self.modified().await.is_some();
        self.touch().await?;
        Ok(!existed)
    }

    pub async fn touch(&self) -> io::Result<()> {
        self.put_small(CREATED, Bytes::new()).await
    }

    async fn put_small(&self, name: &str, data: Bytes) -> io::Result<()> {
        let client = self.client()?;
        client
            .store()
            .put(&self.key(name)?, PutPayload::from(data))
            .await
            .map(drop)
            .map_err(io_err)
    }

    /// The complete chunks, in number order.
    pub async fn chunks(&self) -> io::Result<Vec<Chunk>> {
        let client = self.client()?;
        let mut listing = client.store().list(Some(&client.path(&self.rel)));
        let mut out = Vec::new();
        while let Some(meta) = listing.next().await {
            let meta = meta.map_err(io_err)?;
            let Some(name) = meta.location.filename().map(str::to_string) else {
                continue;
            };
            let Ok(number) = name.parse::<u64>() else {
                continue;
            };
            if valid_chunk(&name) {
                out.push(Chunk {
                    number,
                    name,
                    size: meta.size,
                    modified: meta.last_modified.into(),
                    path: PathBuf::new(),
                });
            }
        }
        out.sort_by_key(|c| c.number);
        Ok(out)
    }

    /// Stream `body` into chunk `name` (at most `limit` bytes); another
    /// spelling of the same number is deleted afterwards, and the directory
    /// touched so an upload still receiving chunks is never swept.
    pub async fn write_chunk(&self, name: &str, body: Body, limit: u64) -> io::Result<u64> {
        let client = self.client()?;
        let staged = stage(
            client,
            self.key(name)?,
            Box::pin(body.into_data_stream()),
            limit,
        )
        .await?;
        let written = staged.size;
        staged.finish(client).await?;
        let number = name.parse::<u64>().map_err(io::Error::other)?;
        let others = spellings(number)
            .filter(|s| s != name)
            .map(|s| self.key(&s))
            .collect::<io::Result<Vec<_>>>()?;
        delete_all(client, others).await?;
        self.touch().await?;
        Ok(written)
    }

    pub async fn set_total(&self, total: u64) -> io::Result<()> {
        self.put_small(TOTAL_LENGTH, Bytes::from(total.to_string()))
            .await
    }

    pub async fn total(&self) -> Option<u64> {
        let client = self.client().ok()?;
        let got = client
            .store()
            .get(&self.key(TOTAL_LENGTH).ok()?)
            .await
            .ok()?;
        let bytes = got.bytes().await.ok()?;
        std::str::from_utf8(&bytes).ok()?.trim().parse().ok()
    }

    /// The chunks' bytes in order, one `GET` stream after another.
    pub fn bytes(
        &self,
        chunks: Vec<Chunk>,
    ) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
        let dir = self.clone();
        futures_util::stream::iter(chunks)
            .then(move |c| {
                let dir = dir.clone();
                async move {
                    let client = dir.client()?;
                    let got = client
                        .store()
                        .get(&dir.key(&c.name)?)
                        .await
                        .map_err(io_err)?;
                    Ok::<_, io::Error>(got.into_stream().map_err(io_err))
                }
            })
            .try_flatten()
    }

    /// Delete every object of the directory.
    pub async fn remove(&self) -> io::Result<()> {
        let client = self.client()?;
        let keys: Vec<ObjectPath> = client
            .store()
            .list(Some(&client.path(&self.rel)))
            .map_ok(|m| m.location)
            .try_collect()
            .await
            .map_err(io_err)?;
        delete_all(client, keys).await
    }
}

/// The upload directory names directly under the storage root.
async fn dirs(storage: &Storage) -> io::Result<Vec<String>> {
    let client = storage.s3_client()?;
    let listed = match client
        .store()
        .list_with_delimiter(Some(&client.path("")))
        .await
    {
        Ok(listed) => listed,
        Err(e) => {
            mark_unreachable(storage.model.id, &e);
            return Err(io_err(e));
        }
    };
    let prefix = dir_prefix();
    Ok(listed
        .common_prefixes
        .iter()
        .filter_map(|p| p.filename().map(str::to_string))
        .filter(|name| name.starts_with(&prefix))
        .collect())
}

/// How many upload directories of `user_prefix` (other than `own`) exist.
pub async fn pending(storage: &Storage, user_prefix: &str, own: &str) -> usize {
    match dirs(storage).await {
        Ok(names) => names
            .iter()
            .filter(|n| n.strip_prefix(user_prefix).is_some_and(|rest| rest != own))
            .count(),
        Err(_) => 0,
    }
}

/// Remove the upload directories untouched for 24 h; returns how many.
pub async fn sweep(storage: &Storage, now: SystemTime) -> io::Result<usize> {
    let mut removed = 0;
    for rel in dirs(storage).await? {
        let dir = S3Dir {
            storage: storage.clone(),
            rel,
        };
        // No `.created` (a crash right after the first chunk): the newest
        // chunk dates it.
        let modified = match dir.modified().await {
            Some(m) => Some(m),
            None => dir.chunks().await?.iter().map(|c| c.modified).max(),
        };
        if modified.is_none_or(|m| is_stale(m, now)) {
            tracing::info!(storage = %storage.model.id, dir = %dir.rel, "Removing stale chunked upload");
            dir.remove().await?;
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_storage_that_failed_is_skipped_for_a_while() {
        let (down, up) = (Uuid::now_v7(), Uuid::now_v7());
        assert!(reachable(down));
        mark_unreachable(down, &"connection refused");
        assert!(!reachable(down));
        assert!(reachable(up));
    }
}
