//! Conditional remove and rename (#129, ADR 0018 amendment): the write
//! acts only while the path still holds the row the caller saw. The check
//! runs inside the write transaction under the path's row lock
//! (`lock_path_row`) — the lock every writer of the path takes — so a
//! replace committed between the caller's own check and the write is seen
//! and refused, never removed or moved. FTP `DELE`/`RNTO` of a session's
//! own upload use it.

use std::io;

use sea_orm::DatabaseConnection;
use tokio::fs;
use uuid::Uuid;

use super::rows::norm;
use super::{EntryStat, Storage, WriteError, entry_stat};
use crate::entity::entry::{self, EntryType};

/// The file row a conditional write expects at its path: this id with
/// these bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    pub id: Uuid,
    pub hash: Option<Vec<u8>>,
}

impl Expected {
    /// What `row` is now.
    pub fn of(row: &entry::Model) -> Self {
        Self {
            id: row.id,
            hash: row.hash.clone(),
        }
    }
}

impl Storage {
    /// [`Storage::remove`] of a file, only while it is still `expected`
    /// (a plain file of the row's size on a local disk); otherwise
    /// [`io::ErrorKind::PermissionDenied`] and nothing changes.
    pub async fn remove_expected(
        &self,
        db: &DatabaseConnection,
        path: &str,
        expected: Expected,
    ) -> Result<(), WriteError> {
        let path = path.to_string();
        self.detached(db, |s, db| async move {
            s.remove_now(&db, &path, Some(&expected)).await
        })
        .await
    }

    /// [`Storage::rename`] without overwrite of a file, only while `from` is
    /// still `expected`; otherwise — `from` gone too — [`io::ErrorKind::PermissionDenied`]
    /// and nothing changes.
    pub async fn rename_expected(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
        expected: Expected,
    ) -> Result<(), WriteError> {
        let (from, to) = (from.to_string(), to.to_string());
        self.detached(db, move |s, db| async move {
            s.rename_now(&db, &from, &to, false, Some(&expected)).await
        })
        .await
    }

    /// Refused unless `row` — the row at `path`, locked by the caller's
    /// transaction — is `expected` and, on a local storage, a plain file of
    /// its size is on disk (an S3 storage's rows are its tree).
    pub(super) async fn check_expected(
        &self,
        row: Option<&entry::Model>,
        path: &str,
        expected: &Expected,
    ) -> Result<(), WriteError> {
        let Some(row) = row.filter(|row| row_matches(row, expected)) else {
            return Err(changed());
        };
        if !self.is_s3() {
            let full = self.resolve_safe_path_lexical(norm(path)).await?;
            let stat = fs::symlink_metadata(&full)
                .await
                .ok()
                .map(|m| entry_stat(&m));
            if !stat.is_some_and(|stat| disk_matches(row, &stat)) {
                return Err(changed());
            }
        }
        Ok(())
    }
}

/// The refusal of a conditional write whose path changed.
pub(super) fn changed() -> WriteError {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "changed since it was checked",
    )
    .into()
}

/// A conditional write's source gone (`NotFound`) is a change too: the
/// caller's claim on it is stale (FTP forgets the upload on this refusal).
/// Without `expected`, `e` as it is.
pub(super) fn gone_is_changed(e: WriteError, expected: Option<&Expected>) -> WriteError {
    match e {
        WriteError::Io(io) if expected.is_some() && io.kind() == io::ErrorKind::NotFound => {
            changed()
        }
        e => e,
    }
}

fn row_matches(row: &entry::Model, expected: &Expected) -> bool {
    row.is_file() && Expected::of(row) == *expected
}

fn disk_matches(row: &entry::Model, stat: &EntryStat) -> bool {
    stat.entry_type == EntryType::File && i64::try_from(stat.size).is_ok_and(|s| s == row.size)
}

#[cfg(test)]
#[path = "expected_tests.rs"]
mod tests;
