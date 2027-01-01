//! What an FTP drop may do to its folder (ADR 0018 decision 2): the drop's
//! folder is the FTP root. Allowed: `STOR` (never over an existing name),
//! `MKD`, `CWD`, `LIST`/`NLST`; `DELE` and `RNFR`/`RNTO` only on files this
//! session stored. Everything else never reaches this module (`502` in
//! [`super::control`]), nor does anything outside the folder or any path
//! through a symlink. Every operation re-checks the drop
//! ([`DropBackend::target`]) and every write goes through the single write
//! path (ADR 0011): streamed and hashed while writing, then processed like
//! any other file.

use std::io;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use tokio::io::AsyncRead;

use super::proto::Reply;
use super::session::DropSession;
use super::stall::Stalled;
use super::{credential, path};
use crate::entity::{entry, entry::EntryType, ftp_drop};
use crate::storage::{Expected, Storage, WriteError, is_temp_name};
use crate::web::ApiError;

/// Read size of an upload's data connection: memory per transfer stays at
/// one chunk, whatever the file size.
const CHUNK: usize = 64 * 1024;

/// A refused or failed operation: the reply that says so.
pub type Result<T> = std::result::Result<T, Reply>;

pub fn denied() -> Reply {
    Reply::new(550, "Permission denied")
}

fn not_available() -> Reply {
    Reply::new(550, "File unavailable")
}

fn local_error() -> Reply {
    Reply::new(451, "Local error, try again")
}

fn io_err(e: &io::Error) -> Reply {
    match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => not_available(),
        _ => local_error(),
    }
}

/// One `LIST`/`NLST` row.
#[derive(Debug)]
pub struct Listed {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub modified: DateTime<Utc>,
}

#[derive(Clone)]
pub struct DropBackend {
    db: DatabaseConnection,
    max_upload_bytes: u64,
    /// An upload with no byte for this long fails ([`Stalled`]).
    stall_timeout: Duration,
}

impl DropBackend {
    pub fn new(db: DatabaseConnection, max_upload_bytes: u64, stall_timeout: Duration) -> Self {
        Self {
            db,
            max_upload_bytes,
            stall_timeout,
        }
    }

    /// The drop's storage and the storage path of `rel` (below the drop
    /// folder, [`path::resolve`]), after checking that the drop still
    /// exists and its owner may still write the folder, and that no symlink
    /// lies on the way.
    async fn target(&self, user: &DropSession, rel: &str) -> Result<(Storage, String)> {
        let found = ftp_drop::Entity::find_by_id(user.drop_id)
            .one(&self.db)
            .await
            .map_err(|_| local_error())?
            .ok_or_else(denied)?;
        let storage =
            credential::authorize(&self.db, found.user_id, found.storage_id, &found.folder)
                .await
                .map_err(|e| match e {
                    ApiError::Db(_) => local_error(),
                    _ => denied(),
                })?;
        if !no_symlink_below(&storage, &found.folder, rel)
            .await
            .map_err(|e| io_err(&e))?
        {
            return Err(denied());
        }
        Ok((storage, path::join(&found.folder, rel)))
    }

    /// [`Self::target`] of a path strictly below the folder (not the folder
    /// itself).
    async fn target_below(&self, user: &DropSession, rel: &str) -> Result<(Storage, String)> {
        if rel.is_empty() {
            return Err(denied());
        }
        self.target(user, rel).await
    }

    /// The row this session stored at `at`, refused unless `at` still holds
    /// it: the same row with the same hash, and a plain file of that size on
    /// disk. Anything written over it since is not the session's upload. A
    /// pre-check only (`RNFR` answers at once): `DELE`/`RNTO` re-check it
    /// under the path's row lock ([`Storage::remove_expected`]).
    async fn own_upload(
        &self,
        user: &mut DropSession,
        storage: &Storage,
        at: &str,
    ) -> Result<Expected> {
        let Some(upload) = user.upload(at) else {
            return Err(denied());
        };
        let row = entry::Entity::find()
            .filter(entry::Column::StorageId.eq(storage.model.id))
            .filter(entry::Column::Path.eq(at))
            .one(&self.db)
            .await
            .map_err(|_| local_error())?;
        let stat = storage.stat_entry(at).await.ok();
        let unchanged = row.zip(stat).is_some_and(|(row, stat)| {
            row.is_file()
                && upload == Expected::of(&row)
                && stat.entry_type == EntryType::File
                && i64::try_from(stat.size).is_ok_and(|size| size == row.size)
        });
        if !unchanged {
            user.forget(at);
            return Err(denied());
        }
        Ok(upload)
    }

    /// A conditional write's refusal ends the session's claim on the path.
    fn settle(
        user: &mut DropSession,
        at: &str,
        done: std::result::Result<(), WriteError>,
    ) -> Result<()> {
        done.map_err(|e| {
            if matches!(&e, WriteError::Io(io) if io.kind() == io::ErrorKind::PermissionDenied) {
                user.forget(at);
            }
            write_err(e)
        })
    }

    /// `CWD`: `rel` is a directory inside the folder.
    pub async fn cwd(&self, user: &DropSession, rel: &str) -> Result<()> {
        let (storage, at) = self.target(user, rel).await?;
        match storage.stat_entry(&at).await {
            Ok(stat) if stat.is_dir() => Ok(()),
            _ => Err(not_available()),
        }
    }

    /// `LIST`/`NLST`: a directory's entries, or the file itself. Symlinks
    /// and in-flight uploads are never listed.
    pub async fn list(&self, user: &DropSession, rel: &str) -> Result<Vec<Listed>> {
        let (storage, at) = self.target(user, rel).await?;
        let stat = storage.stat_entry(&at).await.map_err(|e| io_err(&e))?;
        if stat.entry_type == EntryType::File {
            return Ok(vec![Listed {
                name: path::file_name(&at).to_owned(),
                dir: false,
                size: stat.size,
                modified: stat.modified_at,
            }]);
        }
        if !stat.is_dir() {
            return Err(not_available());
        }
        let listed = storage
            .list_directory_fs(&at)
            .await
            .map_err(|e| io_err(&e))?;
        Ok(listed
            .into_iter()
            .filter(|e| e.entry_type != EntryType::Symlink)
            .filter_map(|e| {
                let name = path::file_name(&e.path).to_owned();
                // A name with a CR/LF would forge listing lines.
                (!is_temp_name(&name) && !path::has_control(&name)).then(|| Listed {
                    name,
                    dir: e.entry_type == EntryType::Directory,
                    size: u64::try_from(e.size).unwrap_or(0),
                    modified: e.modified_at,
                })
            })
            .collect())
    }

    /// Check a `STOR` target before the data connection is taken.
    pub async fn check_store(&self, user: &DropSession, rel: &str) -> Result<()> {
        self.target_below(user, rel).await.map(drop)
    }

    /// `STOR`: stream `input` into a new file at `rel`; its size.
    pub async fn store<R>(&self, user: &mut DropSession, rel: &str, input: R) -> Result<u64>
    where
        R: AsyncRead + Send + Unpin + 'static,
    {
        let (storage, at) = self.target_below(user, rel).await?;
        let input = Stalled::new(input, self.stall_timeout);
        let body = tokio_util::io::ReaderStream::with_capacity(input, CHUNK);
        let row = storage
            .put_new(&self.db, &at, body, self.max_upload_bytes)
            .await
            .map_err(write_err)?;
        tracing::info!(drop_id = %user.drop_id, path = %at, size = row.size, "FTP drop stored a file");
        let size = u64::try_from(row.size).unwrap_or(0);
        user.record(at, Expected::of(&row));
        Ok(size)
    }

    /// `DELE`: only this session's unchanged upload.
    pub async fn delete(&self, user: &mut DropSession, rel: &str) -> Result<()> {
        let (storage, at) = self.target_below(user, rel).await?;
        let upload = self.own_upload(user, &storage, &at).await?;
        let done = storage.remove_expected(&self.db, &at, upload).await;
        Self::settle(user, &at, done)?;
        user.forget(&at);
        Ok(())
    }

    /// `MKD`, `550` when the name exists.
    pub async fn mkdir(&self, user: &DropSession, rel: &str) -> Result<()> {
        let (storage, at) = self.target_below(user, rel).await?;
        if storage.entry_exists(&at).await {
            return Err(not_available());
        }
        storage.mkdir(&self.db, &at).await.map_err(write_err)?;
        Ok(())
    }

    /// `RNFR`: refused at once unless this session stored the file.
    pub async fn rename_from(&self, user: &mut DropSession, rel: &str) -> Result<()> {
        let (storage, at) = self.target_below(user, rel).await?;
        self.own_upload(user, &storage, &at).await.map(drop)
    }

    /// `RNTO`: move this session's unchanged upload, never over a name.
    pub async fn rename(&self, user: &mut DropSession, from: &str, to: &str) -> Result<()> {
        let (storage, from) = self.target_below(user, from).await?;
        let (_, to) = self.target_below(user, to).await?;
        let upload = self.own_upload(user, &storage, &from).await?;
        let done = storage
            .rename_expected(&self.db, &from, &to, upload.clone())
            .await;
        Self::settle(user, &from, done)?;
        user.forget(&from);
        user.record(to, upload);
        Ok(())
    }
}

/// No component of `rel` below the drop folder is a symlink. The folder
/// itself must resolve inside the storage — or, in a storage following
/// external symlinks (ADR 0023 decision 9), may be or lie behind a symlink
/// leading out of it, content behind it being an ordinary part of the
/// storage; symlinks below the folder stay refused either way. A path not
/// created yet is judged by its existing part.
async fn no_symlink_below(storage: &Storage, folder: &str, rel: &str) -> io::Result<bool> {
    let bound = storage.share_bound(folder).await?;
    if storage.is_s3() {
        // A bucket has no symlinks (and no local path to probe); the folder
        // must still exist, as on disk.
        return bound
            .map(|_| true)
            .ok_or_else(|| io::ErrorKind::NotFound.into());
    }
    let Some(mut probe) = bound.map(|b| b.path().to_path_buf()) else {
        return Err(io::ErrorKind::NotFound.into());
    };
    for segment in rel.split('/').filter(|s| !s.is_empty()) {
        probe.push(segment);
        match tokio::fs::symlink_metadata(&probe).await {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(false),
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(true);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// A write-path failure as an FTP reply: an existing name is 550, a body
/// over `MAX_UPLOAD_BYTES` 552, a refused path 550, a storage that moved
/// during the write 450, a data connection that broke or stalled 426.
fn write_err(e: WriteError) -> Reply {
    match e {
        // The storage moved during the write (`storage::lock`): retry.
        WriteError::Io(e) if crate::storage::is_storage_moved(&e) => {
            Reply::new(450, "Storage changed, try again")
        }
        WriteError::Io(e) => match e.kind() {
            io::ErrorKind::AlreadyExists => Reply::new(550, "File exists"),
            io::ErrorKind::FileTooLarge => Reply::new(552, "File exceeds the upload limit"),
            io::ErrorKind::InvalidInput | io::ErrorKind::PermissionDenied => denied(),
            io::ErrorKind::TimedOut
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof => {
                Reply::new(426, "Data connection closed, transfer aborted")
            }
            _ => {
                tracing::warn!(error = %e, "FTP drop write failed");
                local_error()
            }
        },
        WriteError::Db(e) => {
            tracing::error!(error = %e, "FTP drop write: database error");
            local_error()
        }
    }
}

#[cfg(test)]
#[path = "backend_tests.rs"]
mod tests;
