//! The libunftp storage backend of an FTP drop (ADR 0018 decision 2): the
//! drop's folder is the FTP root. Allowed: `STOR` (never over an existing
//! name), `MKD`, `CWD`, `LIST`/`NLST`/`SIZE`/`MDTM`; `DELE` and `RNFR`/
//! `RNTO` only on files this session stored. Refused: `RETR` (and so
//! `SITE MD5`), `RMD`, appends (`APPE` only stores a new name, like
//! `STOR`), `REST` resumes, anything outside the folder
//! and any path through a symlink. Every operation re-checks the drop
//! ([`DropBackend::target`]) and every write goes through the single write
//! path (ADR 0011): streamed and hashed while writing, then processed like
//! any other file.

use std::fmt::Debug;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use async_trait::async_trait;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use unftp_core::storage::{Error, ErrorKind, Fileinfo, Metadata, Result, StorageBackend};

use super::session::{DropSession, Upload};
use super::{credential, path};
use crate::entity::{entry, entry::EntryType, ftp_drop};
use crate::storage::{Storage, WriteError, is_temp_name};
use crate::web::ApiError;

/// Read size of an upload's data connection: memory per transfer stays at
/// one chunk, whatever the file size.
const CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct DropBackend {
    db: DatabaseConnection,
    max_upload_bytes: u64,
}

impl DropBackend {
    pub fn new(db: DatabaseConnection, max_upload_bytes: u64) -> Self {
        Self {
            db,
            max_upload_bytes,
        }
    }

    /// The drop's storage and the storage path `ftp_path` names, after
    /// checking that the drop still exists and its owner may still write the
    /// folder, that the path stays inside the folder and that no symlink
    /// lies on its way.
    async fn target(&self, user: &DropSession, ftp_path: &Path) -> Result<(Storage, String)> {
        let found = ftp_drop::Entity::find_by_id(user.drop_id)
            .one(&self.db)
            .await
            .map_err(|e| Error::new(ErrorKind::LocalError, e))?
            .ok_or(ErrorKind::PermissionDenied)?;
        let storage =
            credential::authorize(&self.db, found.user_id, found.storage_id, &found.folder)
                .await
                .map_err(|e| match e {
                    ApiError::Db(e) => Error::new(ErrorKind::LocalError, e),
                    _ => ErrorKind::PermissionDenied.into(),
                })?;
        let rel = path::relative(ftp_path).ok_or(ErrorKind::PermissionDenied)?;
        if !no_symlink_below(&storage, &found.folder, &rel).await? {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok((storage, path::join(&found.folder, &rel)))
    }

    /// [`Self::target`] of a path strictly below the folder (not the folder
    /// itself).
    async fn target_below(&self, user: &DropSession, ftp_path: &Path) -> Result<(Storage, String)> {
        if path::relative(ftp_path).is_some_and(|rel| rel.is_empty()) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        self.target(user, ftp_path).await
    }

    /// Refused unless `at` is still the file this session stored there: the
    /// same row with the same hash, and a plain file of that size on disk.
    /// Anything written over it since is not the session's upload.
    async fn own_upload(&self, user: &DropSession, storage: &Storage, at: &str) -> Result<()> {
        let Some(upload) = user.upload(at) else {
            return Err(ErrorKind::PermissionDenied.into());
        };
        let row = entry::Entity::find()
            .filter(entry::Column::StorageId.eq(storage.model.id))
            .filter(entry::Column::Path.eq(at))
            .one(&self.db)
            .await
            .map_err(|e| Error::new(ErrorKind::LocalError, e))?;
        let stat = storage.stat_entry(at).await.ok();
        let unchanged = row.zip(stat).is_some_and(|(row, stat)| {
            row.is_file()
                && upload
                    == Upload {
                        id: row.id,
                        hash: row.hash,
                    }
                && stat.entry_type == EntryType::File
                && i64::try_from(stat.size).is_ok_and(|size| size == row.size)
        });
        if !unchanged {
            user.forget(at);
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

/// No component of `rel` below the drop folder is a symlink (the folder
/// itself must resolve inside the storage). A path not created yet is judged
/// by its existing part.
async fn no_symlink_below(storage: &Storage, folder: &str, rel: &str) -> io::Result<bool> {
    let bound = storage.share_bound(folder).await?;
    if storage.is_s3() {
        // A bucket has no symlinks (and no local path to probe); the folder
        // must still exist, as on disk.
        return bound
            .map(|_| true)
            .ok_or_else(|| io::ErrorKind::NotFound.into());
    }
    let Some(mut probe) = bound else {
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
/// during the write 450.
fn write_err(e: WriteError) -> Error {
    match e {
        // The storage moved during the write (`storage::lock`): retry.
        WriteError::Io(e) if crate::storage::is_storage_moved(&e) => {
            Error::new(ErrorKind::TransientFileNotAvailable, e)
        }
        WriteError::Io(e) => match e.kind() {
            io::ErrorKind::AlreadyExists => Error::new(ErrorKind::PermanentFileNotAvailable, e),
            io::ErrorKind::FileTooLarge => Error::new(ErrorKind::ExceededStorageAllocationError, e),
            io::ErrorKind::InvalidInput | io::ErrorKind::PermissionDenied => {
                Error::new(ErrorKind::PermissionDenied, e)
            }
            _ => Error::from(e),
        },
        WriteError::Db(e) => {
            tracing::error!(error = %e, "FTP drop write: database error");
            Error::new(ErrorKind::LocalError, e)
        }
    }
}

/// What `LIST`, `SIZE` and `MDTM` report.
#[derive(Debug)]
pub struct DropMeta {
    len: u64,
    dir: bool,
    modified: SystemTime,
}

impl Metadata for DropMeta {
    fn len(&self) -> u64 {
        self.len
    }
    fn is_dir(&self) -> bool {
        self.dir
    }
    fn is_file(&self) -> bool {
        !self.dir
    }
    fn is_symlink(&self) -> bool {
        false
    }
    fn modified(&self) -> Result<SystemTime> {
        Ok(self.modified)
    }
    fn gid(&self) -> u32 {
        0
    }
    fn uid(&self) -> u32 {
        0
    }
}

#[async_trait]
impl StorageBackend<DropSession> for DropBackend {
    type Metadata = DropMeta;

    async fn metadata<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &DropSession,
        path: P,
    ) -> Result<DropMeta> {
        let (storage, at) = self.target(user, path.as_ref()).await?;
        let stat = storage.stat_entry(&at).await?;
        Ok(DropMeta {
            len: stat.size,
            dir: stat.is_dir(),
            modified: stat.modified_at.into(),
        })
    }

    /// Only `RNFR` asks for this: refused unless this session stored the
    /// file, so a rename of anything else fails at once.
    async fn symlink_metadata<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &DropSession,
        path: P,
    ) -> Result<DropMeta> {
        let (storage, at) = self.target_below(user, path.as_ref()).await?;
        self.own_upload(user, &storage, &at).await?;
        self.metadata(user, path).await
    }

    async fn list<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &DropSession,
        path: P,
    ) -> Result<Vec<Fileinfo<PathBuf, DropMeta>>> {
        let (storage, at) = self.target(user, path.as_ref()).await?;
        let listed = storage.list_directory_fs(&at).await?;
        Ok(listed
            .into_iter()
            .filter(|e| e.entry_type != EntryType::Symlink)
            .filter_map(|e| {
                let name = e.path.rsplit('/').next()?.to_string();
                (!is_temp_name(&name)).then(|| Fileinfo {
                    path: PathBuf::from(name),
                    metadata: DropMeta {
                        len: u64::try_from(e.size).unwrap_or(0),
                        dir: e.entry_type == EntryType::Directory,
                        modified: e.modified_at.into(),
                    },
                })
            })
            .collect())
    }

    /// No downloads (`RETR`).
    async fn get<P: AsRef<Path> + Send + Debug>(
        &self,
        _user: &DropSession,
        _path: P,
        _start_pos: u64,
    ) -> Result<Box<dyn tokio::io::AsyncRead + Send + Sync + Unpin>> {
        Err(ErrorKind::PermissionDenied.into())
    }

    async fn put<
        P: AsRef<Path> + Send + Debug,
        R: tokio::io::AsyncRead + Send + Sync + Unpin + 'static,
    >(
        &self,
        user: &DropSession,
        input: R,
        path: P,
        start_pos: u64,
    ) -> Result<u64> {
        // `REST` + `STOR` and an `APPE` to an existing file would extend it
        // (libunftp starts an `APPE` at the file's size, at 0 for a new name).
        if start_pos != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let (storage, at) = self.target_below(user, path.as_ref()).await?;
        let body = tokio_util::io::ReaderStream::with_capacity(input, CHUNK);
        let row = storage
            .put_new(&self.db, &at, body, self.max_upload_bytes)
            .await
            .map_err(write_err)?;
        tracing::info!(drop_id = %user.drop_id, path = %at, size = row.size, "FTP drop stored a file");
        let size = u64::try_from(row.size).unwrap_or(0);
        user.record(
            at,
            Upload {
                id: row.id,
                hash: row.hash,
            },
        );
        Ok(size)
    }

    async fn del<P: AsRef<Path> + Send + Debug>(&self, user: &DropSession, path: P) -> Result<()> {
        let (storage, at) = self.target_below(user, path.as_ref()).await?;
        self.own_upload(user, &storage, &at).await?;
        storage.remove(&self.db, &at).await.map_err(write_err)?;
        user.forget(&at);
        Ok(())
    }

    async fn mkd<P: AsRef<Path> + Send + Debug>(&self, user: &DropSession, path: P) -> Result<()> {
        let (storage, at) = self.target_below(user, path.as_ref()).await?;
        if storage.entry_exists(&at).await {
            return Err(ErrorKind::PermanentFileNotAvailable.into());
        }
        storage.mkdir(&self.db, &at).await.map_err(write_err)?;
        Ok(())
    }

    async fn rename<P: AsRef<Path> + Send + Debug>(
        &self,
        user: &DropSession,
        from: P,
        to: P,
    ) -> Result<()> {
        let (storage, from) = self.target_below(user, from.as_ref()).await?;
        let (_, to) = self.target_below(user, to.as_ref()).await?;
        self.own_upload(user, &storage, &from).await?;
        let upload = user.upload(&from).ok_or(ErrorKind::PermissionDenied)?;
        storage
            .rename(&self.db, &from, &to, false)
            .await
            .map_err(write_err)?;
        user.forget(&from);
        user.record(to, upload);
        Ok(())
    }

    /// No directory removal.
    async fn rmd<P: AsRef<Path> + Send + Debug>(
        &self,
        _user: &DropSession,
        _path: P,
    ) -> Result<()> {
        Err(ErrorKind::PermissionDenied.into())
    }

    async fn cwd<P: AsRef<Path> + Send + Debug>(&self, user: &DropSession, path: P) -> Result<()> {
        let (storage, at) = self.target(user, path.as_ref()).await?;
        match storage.stat_entry(&at).await {
            Ok(stat) if stat.is_dir() => Ok(()),
            Ok(_) => Err(ErrorKind::PermanentDirectoryNotAvailable.into()),
            Err(e) => Err(Error::new(ErrorKind::PermanentDirectoryNotAvailable, e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_errors_map_to_ftp_replies() {
        let io = |k: io::ErrorKind| WriteError::Io(io::Error::from(k));
        assert_eq!(
            write_err(io(io::ErrorKind::AlreadyExists)).kind(),
            ErrorKind::PermanentFileNotAvailable
        );
        assert_eq!(
            write_err(io(io::ErrorKind::FileTooLarge)).kind(),
            ErrorKind::ExceededStorageAllocationError
        );
        assert_eq!(
            write_err(io(io::ErrorKind::InvalidInput)).kind(),
            ErrorKind::PermissionDenied
        );
        let moved = io::Error::new(io::ErrorKind::ResourceBusy, crate::storage::StorageMoved);
        assert_eq!(
            write_err(WriteError::Io(moved)).kind(),
            ErrorKind::TransientFileNotAvailable
        );
        assert_ne!(
            write_err(io(io::ErrorKind::ResourceBusy)).kind(),
            ErrorKind::TransientFileNotAvailable,
            "a genuine EBUSY is no moved storage"
        );
        assert_eq!(
            write_err(WriteError::Db(sea_orm::DbErr::Custom("x".into()))).kind(),
            ErrorKind::LocalError
        );
    }

    #[test]
    fn metadata_reports_plain_files_and_directories() {
        let now = SystemTime::now();
        let file = DropMeta {
            len: 3,
            dir: false,
            modified: now,
        };
        assert!(file.is_file() && !file.is_dir() && !file.is_symlink());
        assert_eq!(file.len(), 3);
        assert_eq!(file.modified().expect("mtime"), now);
    }
}
