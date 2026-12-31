//! Where a chunked upload's directory lives (ADR 0017, ADR 0021 decision
//! 6): on the target storage's disk (`chunk_dir`) for a local storage, as a
//! hidden key prefix in its bucket (`chunk_s3`) for an S3 one. Same name,
//! same semantics — chunks, `OC-Total-Length`, the 24 h sweep.

use axum::body::Body;
use sea_orm::{ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter};
use std::io;
use std::path::PathBuf;
use std::time::SystemTime;
use uuid::Uuid;

use super::chunk_dir::{self, ByteStream, Chunk, dir_prefix};
use super::chunk_s3::{self, S3Dir};
use crate::entity::storage;
use crate::storage::Storage;
use crate::web::ApiError;
use crate::web::access::ContentAccess;

/// One upload directory.
#[derive(Debug, Clone)]
pub enum ChunkDir {
    Local(PathBuf),
    S3(Box<S3Dir>),
}

impl ChunkDir {
    /// The directory of upload `id` of `user_id` on storage `model`.
    pub fn of(model: &storage::Model, db: &DatabaseConnection, user_id: Uuid, id: &str) -> Self {
        match model.is_s3() {
            true => Self::S3(Box::new(S3Dir {
                storage: Storage::open(model.clone(), db),
                rel: format!("{}{user_id}-{id}", dir_prefix()),
            })),
            false => Self::Local(chunk_dir::dir_in(model, user_id, id)),
        }
    }

    /// When it was created or last touched; `None` when it does not exist.
    pub async fn modified(&self) -> Option<SystemTime> {
        match self {
            Self::Local(dir) => tokio::fs::metadata(dir)
                .await
                .ok()
                .filter(|m| m.is_dir())
                .and_then(|m| m.modified().ok()),
            Self::S3(dir) => dir.modified().await,
        }
    }

    /// Create it; an existing one is touched instead (`Ok(false)`).
    pub async fn create(&self) -> io::Result<bool> {
        match self {
            Self::Local(dir) => match tokio::fs::create_dir(dir).await {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    chunk_dir::touch(dir).await?;
                    Ok(false)
                }
                Err(e) => Err(e),
            },
            Self::S3(dir) => dir.create().await,
        }
    }

    pub async fn chunks(&self) -> io::Result<Vec<Chunk>> {
        match self {
            Self::Local(dir) => chunk_dir::chunks(dir).await,
            Self::S3(dir) => dir.chunks().await,
        }
    }

    pub async fn write_chunk(&self, name: &str, body: Body, limit: u64) -> io::Result<u64> {
        match self {
            Self::Local(dir) => chunk_dir::write_chunk(dir, name, body, limit).await,
            Self::S3(dir) => dir.write_chunk(name, body, limit).await,
        }
    }

    pub async fn set_total(&self, total: u64) -> io::Result<()> {
        match self {
            Self::Local(dir) => chunk_dir::set_total(dir, total).await,
            Self::S3(dir) => dir.set_total(total).await,
        }
    }

    pub async fn total(&self) -> Option<u64> {
        match self {
            Self::Local(dir) => chunk_dir::total(dir).await,
            Self::S3(dir) => dir.total().await,
        }
    }

    /// `chunks`' bytes in order, holding exactly `expected` bytes (else the
    /// stream ends in [`io::ErrorKind::InvalidData`]).
    pub fn concat(&self, chunks: Vec<Chunk>, expected: u64) -> ByteStream {
        match self {
            Self::Local(_) => {
                chunk_dir::concat(chunks.into_iter().map(|c| c.path).collect(), expected)
            }
            Self::S3(dir) => chunk_dir::checked(dir.bytes(chunks), expected),
        }
    }

    /// Delete it with its chunks (logged on failure).
    pub async fn remove(&self) {
        let result = match self {
            Self::Local(dir) => tokio::fs::remove_dir_all(dir).await,
            Self::S3(dir) => dir.remove().await,
        };
        if let Err(e) = result {
            tracing::warn!(dir = %self, error = %e, "Failed to remove upload directory");
        }
    }

    /// Whether both name the same directory.
    pub fn same(&self, other: &Self) -> bool {
        self.to_string() == other.to_string()
    }
}

impl std::fmt::Display for ChunkDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(dir) => write!(f, "{}", dir.display()),
            Self::S3(dir) => write!(f, "s3:{}/{}", dir.storage.model.id, dir.rel),
        }
    }
}

/// The storages that may hold the upload directories of a caller reaching
/// `access`: the ones it reaches (an upload is created only on a storage its user can write; one
/// whose access is gone is left to the sweep), filtered in SQL. The other
/// storages — maybe many, some S3 ones unreachable — are never asked. A
/// request loads them once and passes them to [`find`] and
/// [`pending_others`].
pub async fn user_storages(
    access: &ContentAccess,
    db: &DatabaseConnection,
) -> Result<Vec<storage::Model>, ApiError> {
    let query = storage::Entity::find();
    let query = match access {
        ContentAccess::All => query,
        ContentAccess::Scoped { full, roots, .. } => query.filter(
            storage::Column::Id.is_in(
                full.iter()
                    .copied()
                    .chain(roots.iter().map(|r| r.storage_id)),
            ),
        ),
    };
    Ok(query.all(db).await?)
}

/// Every existing directory of upload `id` of `user_id` in `storages`
/// ([`user_storages`]), newest first (one, normally: `MKCOL` removes the
/// others).
pub async fn find(
    storages: &[storage::Model],
    db: &DatabaseConnection,
    user_id: Uuid,
    id: &str,
) -> Vec<(storage::Model, ChunkDir)> {
    let mut found = Vec::new();
    for s in storages {
        if s.is_s3() && !chunk_s3::reachable(s.id) {
            continue;
        }
        let dir = ChunkDir::of(s, db, user_id, id);
        if let Some(modified) = dir.modified().await {
            found.push((modified, s.clone(), dir));
        }
    }
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found.into_iter().map(|(_, s, d)| (s, d)).collect()
}

/// How many uploads of `user_id` other than `id` are pending in `storages`
/// ([`user_storages`]; an unreadable root or bucket counts none). Reads
/// each root on every `MKCOL` — one `LIST` page per 1000 root entries of an
/// S3 storage; accepted for now: storages are few and `MKCOL` comes once
/// per upload, not per chunk. An S3 storage that just failed is skipped
/// ([`chunk_s3::reachable`]).
pub async fn pending_others(
    storages: &[storage::Model],
    db: &DatabaseConnection,
    user_id: Uuid,
    id: &str,
) -> usize {
    let prefix = format!("{}{user_id}-", dir_prefix());
    let mut count = 0;
    for s in storages {
        count += match s.is_s3() {
            true if !chunk_s3::reachable(s.id) => 0,
            true => chunk_s3::pending(&Storage::open(s.clone(), db), &prefix, id).await,
            false => chunk_dir::local_pending(std::path::Path::new(&s.path), &prefix, id).await,
        };
    }
    count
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

/// Remove the upload directories of every storage that were not touched
/// for 24 h; returns how many. A storage that cannot be read is skipped
/// (logged).
pub async fn sweep_stale(db: &DatabaseConnection, now: SystemTime) -> Result<usize, DbErr> {
    let mut removed = 0;
    for s in storage::Entity::find().all(db).await? {
        let id = s.id;
        let result = match s.is_s3() {
            true if !chunk_s3::reachable(id) => Ok(0),
            true => chunk_s3::sweep(&Storage::open(s, db), now).await,
            false => chunk_dir::local_sweep(std::path::Path::new(&s.path), now).await,
        };
        match result {
            Ok(n) => removed += n,
            Err(e) => tracing::warn!(storage = %id, error = %e, "cannot sweep upload directories"),
        }
    }
    Ok(removed)
}
