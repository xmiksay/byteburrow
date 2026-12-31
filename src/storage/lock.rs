//! The storage-row lock of the write path (#133, ADR 0021 amendment
//! 2026-12-31). Every write transaction — put, put_new, mkdir, rename,
//! copy, remove, the reconcile/scan writes, the re-hash and the S3
//! set-aside recovery — first takes `FOR KEY SHARE` on its storage's row.
//! Writers never block each other on it (key-share locks are compatible
//! with each other, and with the `FOR KEY SHARE` the `entry` foreign key
//! takes anyway), but the storage update (`PUT /api/storage/{id}`) locks
//! the row `FOR UPDATE` and checks that a changed bucket or prefix leaves
//! no entry behind in the same transaction: it waits for every write in
//! flight, and once it holds the lock a write that starts waits for it,
//! then sees the new location and is refused ([`StorageMoved`], 409) — its
//! rows would name keys (or files) that are not at the new location.
//! While the update still waits, new key-share lockers are not queued
//! behind it, so a steady stream of writes can delay a location change —
//! accepted for an admin operation. Every update takes `FOR UPDATE`, one
//! that keeps the location too (owner decision), so it waits for writes.
//!
//! Lock order: the storage row first, before any advisory path lock or
//! `entry` row lock, and the update takes no path lock, so the two never
//! wait on each other in a cycle. Deleting a storage (`gc::purge_storage`)
//! locks the row `FOR UPDATE` before its `entry` rows for the same reason.

use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, FromQueryResult,
    Statement, TransactionTrait,
};
use std::io;

use super::Storage;
use super::write::WriteError;
use crate::entity::storage;

/// Where a storage's files live: the directory of a local storage, the
/// bucket and prefix of an S3 one.
#[derive(Debug, FromQueryResult)]
struct Location {
    path: String,
    s3_bucket: Option<String>,
    s3_prefix: Option<String>,
}

impl Location {
    fn of(model: &storage::Model) -> Self {
        Self {
            path: model.path.clone(),
            s3_bucket: model.s3_bucket.clone(),
            s3_prefix: model.s3_prefix.clone(),
        }
    }

    /// Whether both name the same place (`None` and `""` are one prefix).
    fn same(&self, other: &Self) -> bool {
        self.path == other.path
            && self.s3_bucket == other.s3_bucket
            && self.s3_prefix.as_deref().unwrap_or_default()
                == other.s3_prefix.as_deref().unwrap_or_default()
    }
}

/// The refusal of a write whose storage moved since it was opened: the
/// inner error of an [`io::ErrorKind::ResourceBusy`] error, so the doors
/// answer it 409 (FTP 450) — a retry opens the storage at its new location
/// — while a genuine `EBUSY` from the OS keeps its 500.
#[derive(Debug)]
pub struct StorageMoved;

impl std::fmt::Display for StorageMoved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the storage's location changed during the write; retry it")
    }
}

impl std::error::Error for StorageMoved {}

/// Whether `e` is the [`StorageMoved`] refusal.
pub fn is_storage_moved(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<StorageMoved>())
}

impl Storage {
    /// A write transaction: begun, the storage row locked `FOR KEY SHARE`
    /// ([`Storage::lock_storage_row`]).
    pub(crate) async fn begin_write(
        &self,
        db: &DatabaseConnection,
    ) -> Result<DatabaseTransaction, WriteError> {
        let txn = db.begin().await?;
        self.lock_storage_row(&txn).await?;
        Ok(txn)
    }

    /// Lock this storage's row `FOR KEY SHARE` for the rest of the
    /// transaction; `NotFound` when the storage is gone, [`StorageMoved`]
    /// when its location is no longer the one this handle was opened with.
    pub(crate) async fn lock_storage_row<C: ConnectionTrait>(
        &self,
        db: &C,
    ) -> Result<(), WriteError> {
        let current = Location::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT path, s3_bucket, s3_prefix FROM storage WHERE id = $1 FOR KEY SHARE",
            [self.model.id.into()],
        ))
        .one(db)
        .await?;
        match current {
            None => Err(io::Error::new(io::ErrorKind::NotFound, "storage deleted").into()),
            Some(at) if !at.same(&Location::of(&self.model)) => {
                Err(io::Error::new(io::ErrorKind::ResourceBusy, StorageMoved).into())
            }
            Some(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &str, bucket: Option<&str>, prefix: Option<&str>) -> Location {
        Location {
            path: path.into(),
            s3_bucket: bucket.map(Into::into),
            s3_prefix: prefix.map(Into::into),
        }
    }

    #[test]
    fn only_the_moved_refusal_is_recognised() {
        let moved = io::Error::new(io::ErrorKind::ResourceBusy, StorageMoved);
        assert!(is_storage_moved(&moved));
        assert!(!is_storage_moved(&io::Error::from(
            io::ErrorKind::ResourceBusy
        )));
        assert!(!is_storage_moved(&io::Error::from_raw_os_error(16)));
        assert!(!is_storage_moved(&io::Error::other("busy")));
    }

    #[test]
    fn a_location_is_the_path_or_the_bucket_and_prefix() {
        assert!(at("/srv/a", None, None).same(&at("/srv/a", None, None)));
        assert!(!at("/srv/a", None, None).same(&at("/srv/b", None, None)));
        assert!(at("", Some("b"), None).same(&at("", Some("b"), Some(""))));
        assert!(!at("", Some("b"), Some("p")).same(&at("", Some("b"), Some("q"))));
        assert!(!at("", Some("b"), Some("p")).same(&at("", Some("c"), Some("p"))));
    }
}
