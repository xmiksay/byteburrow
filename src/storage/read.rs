//! Backend-independent read API (ADR 0016, issue #90): `stat` + ranged byte
//! stream. The file-byte responses — raw downloads, the browsable index,
//! public share links and DAV GET — go through these two calls and never
//! touch a local filesystem path. Each method dispatches to the S3 backend
//! (`s3/read.rs`, ADR 0021) for an S3 storage, as do `read_file`,
//! `stat_entry` and `list_directory_fs`.
//!
//! The local backend keeps its rules here: paths resolve canonically inside
//! the storage root (a symlink leaving it is refused), and only regular files
//! are streamed — a FIFO, socket or device node is `NotFound`, never opened.

use super::{DirectoryEntry, SNIFF_LEN, Storage, detect, is_temp_name};
use crate::entity::entry::{self, EntryType};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::Stream;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// How a caller reaches a storage path — and so what a listing of it is
/// bounded by ([`Storage::list_visible`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathAccess {
    /// Admin, storage owner or default-group member: the whole storage.
    Storage,
    /// Only through the share rooted at this storage path (a recipient or a
    /// token holder; `""` = a share of the storage root); the path also
    /// resolves (following symlinks) inside it.
    Share(String),
}

impl PathAccess {
    /// The storage path a listing must stay within: a symlink resolving
    /// outside it is not shown.
    pub fn within(&self) -> &str {
        match self {
            Self::Storage => "",
            Self::Share(root) => root,
        }
    }
}

/// A stream of file bytes; never buffers the whole file.
pub type ByteStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;

/// What a reader needs to know about one path before streaming it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectStat {
    /// `File`, `Directory`, or `Symlink` (any other non-regular file).
    pub kind: EntryType,
    pub size: u64,
    pub modified_at: DateTime<Utc>,
    /// Strong validator derived from size + mtime in µs ([`etag`]).
    pub etag: String,
    /// The file's content type: the one stored at write time
    /// ([`Storage::stat_stored`]), else [`detect`]ed from its name and
    /// leading bytes; empty for anything but a regular file.
    pub content_type: String,
}

impl ObjectStat {
    pub fn is_file(&self) -> bool {
        self.kind == EntryType::File
    }

    pub fn is_dir(&self) -> bool {
        self.kind == EntryType::Directory
    }
}

/// Entity tag of a file version: size + mtime in microseconds, quoted. Strong
/// (it backs `If-Range`), so whole seconds would be too coarse: a same-size
/// rewrite within one second would keep the tag. Microseconds is the DB
/// row's mtime precision (both truncate), so a DAV PUT can report the tag a
/// later GET returns.
pub fn etag(size: u64, modified_at: DateTime<Utc>) -> String {
    let mtime = u64::try_from(modified_at.timestamp_micros()).unwrap_or(0);
    format!("\"{size:x}-{mtime:x}\"")
}

impl Storage {
    /// Kind, size, mtime, ETag and content type of `path`, the type
    /// [`detect`]ed from the file itself. `NotFound` when it does not
    /// exist; `PermissionDenied` when it resolves outside the root.
    pub async fn stat(&self, path: &str) -> io::Result<ObjectStat> {
        self.stat_typed(path, None).await
    }

    /// [`Self::stat`] with the content type stored in the path's `entry`
    /// row; detected only when there is no row, it has no type yet, or the
    /// file changed on disk since the row was written (re-hash pending).
    pub async fn stat_stored(
        &self,
        db: &sea_orm::DatabaseConnection,
        path: &str,
    ) -> io::Result<ObjectStat> {
        let row = super::rows::find_row(db, self.model.id, super::rows::norm(path))
            .await
            .map_err(io::Error::other)?;
        self.stat_typed(path, row).await
    }

    async fn stat_typed(&self, path: &str, row: Option<entry::Model>) -> io::Result<ObjectStat> {
        if self.is_s3() {
            return self.s3_stat(path).await;
        }
        let (_, stat) = self.resolve_entry(path).await?;
        let stored = row
            .filter(|row| super::rows::same_stat(row, &stat))
            .and_then(|row| row.content_type);
        let content_type = match (stat.entry_type, stored) {
            (EntryType::File, Some(stored)) => stored,
            (EntryType::File, None) => {
                let head = self.read_file_prefix(path, SNIFF_LEN).await?;
                detect(path, &head).to_string()
            }
            _ => String::new(),
        };
        Ok(ObjectStat {
            kind: stat.entry_type,
            size: stat.size,
            modified_at: stat.modified_at,
            etag: etag(stat.size, stat.modified_at),
            content_type,
        })
    }

    /// Stream `range` (byte offsets, end exclusive) of the regular file at
    /// `path`. `UnexpectedEof` when the file as opened is shorter than
    /// `range.end` (it shrank since the caller's `stat`), so a response
    /// planned from that stat is never cut short mid-body.
    pub async fn read_range(&self, path: &str, range: Range<u64>) -> io::Result<ByteStream> {
        if self.is_s3() {
            return self.s3_read_range(path, range).await;
        }
        let full_path = self.resolve_safe_path(path).await?;
        // Checked before opening: opening a FIFO blocks until a writer comes.
        if !tokio::fs::metadata(&full_path).await?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "not a regular file",
            ));
        }
        let mut file = tokio::fs::File::open(&full_path).await?;
        if file.metadata().await?.len() < range.end {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "file changed since stat",
            ));
        }
        file.seek(io::SeekFrom::Start(range.start)).await?;
        let len = range.end.saturating_sub(range.start);
        // 64 KiB chunks: the default 4 KiB means many small reads and frames
        // for every large download.
        Ok(Box::pin(tokio_util::io::ReaderStream::with_capacity(
            file.take(len),
            64 * 1024,
        )))
    }

    /// The kind of `path` (following symlinks inside the root) without
    /// sniffing its content: the cheap check before a listing.
    pub async fn kind(&self, path: &str) -> io::Result<EntryType> {
        Ok(self.stat_entry(path).await?.entry_type)
    }

    /// The listing a reader is shown: [`Self::list_directory_fs`] without
    /// in-progress upload temp files, with each symlink reported as its
    /// target's kind, size and times — and dropped when it is broken or
    /// resolves outside `access.within()` (the storage root, or the share's
    /// root). A share-bounded listing ([`PathAccess::Share`]: token holders,
    /// share-only recipients — also of a share at the storage root) hides
    /// names matching the storage's ignore patterns too; owners and
    /// storage-wide users see them (`.git` for a DAV sync client).
    pub async fn list_visible(
        &self,
        path: &str,
        access: &PathAccess,
    ) -> io::Result<Vec<DirectoryEntry>> {
        let share_bounded = matches!(access, PathAccess::Share(_));
        let patterns = crate::ignore::parse_patterns(&self.model.ignore_patterns);
        if self.is_s3() {
            // No symlinks: the listing itself, minus temps and ignored names.
            let mut listed = self.s3_list(path).await?;
            listed.retain(|e| {
                let name = e.path.rsplit('/').next().unwrap_or_default();
                !is_temp_name(name)
                    && !(share_bounded && crate::ignore::is_ignored(name, &patterns))
            });
            return Ok(listed);
        }
        let bound = self.resolve_safe_path(access.within()).await?;
        let mut visible = Vec::new();
        for mut e in self.list_directory_fs(path).await? {
            let name = e.path.rsplit('/').next().unwrap_or_default();
            if is_temp_name(name) || (share_bounded && crate::ignore::is_ignored(name, &patterns)) {
                continue;
            }
            if e.entry_type == EntryType::Symlink {
                let Ok((full, target)) = self.resolve_entry(&e.path).await else {
                    continue;
                };
                if !full.starts_with(&bound) || target.entry_type == EntryType::Symlink {
                    continue;
                }
                e.entry_type = target.entry_type;
                e.size = i64::try_from(target.size).unwrap_or(i64::MAX);
                e.modified_at = target.modified_at;
                e.created_at = target.created_at.unwrap_or(target.modified_at);
            }
            visible.push(e);
        }
        Ok(visible)
    }

    /// Whether storage path `path` resolves, following symlinks, inside
    /// storage path `root`. A path not created yet is judged by its deepest
    /// existing ancestor. Confines a share token to its subtree even when a
    /// symlink inside the share points elsewhere in the storage.
    pub async fn resolves_within(&self, root: &str, path: &str) -> io::Result<bool> {
        if self.is_s3() {
            return Ok(super::s3::lexical(path).starts_with(super::s3::lexical(root)));
        }
        let bound = self.resolve_safe_path(root).await?;
        self.resolves_under(&bound, path).await
    }

    /// The canonical location of share root `root`, the `bound` for
    /// [`Self::resolves_under`]: `None` when it (or the storage root) does
    /// not exist or resolves outside the storage — a share that reaches
    /// nothing. Other I/O errors (EIO, EACCES) are returned.
    pub async fn share_bound(&self, root: &str) -> io::Result<Option<PathBuf>> {
        if self.is_s3() {
            return self.s3_share_bound(root).await;
        }
        let gone = |e: &io::Error| {
            matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        };
        let base = match tokio::fs::canonicalize(&self.model.path).await {
            Ok(base) => base,
            Err(e) if gone(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        match tokio::fs::canonicalize(self.join_sub_path(&base, root)).await {
            Ok(full) => Ok(full.starts_with(&base).then_some(full)),
            Err(e) if gone(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// [`Self::resolves_within`] against an already resolved root (`bound`,
    /// from [`Self::share_bound`]), so a caller checking many paths resolves
    /// the root once.
    pub async fn resolves_under(&self, bound: &Path, path: &str) -> io::Result<bool> {
        if self.is_s3() {
            return Ok(super::s3::lexical(path).starts_with(bound));
        }
        let mut probe = path.trim_matches('/');
        loop {
            match self.resolve_safe_path(probe).await {
                Ok(full) => return Ok(full.starts_with(bound)),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Ok(false),
                Err(e)
                    if !probe.is_empty()
                        && matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                {
                    probe = probe.rsplit_once('/').map_or("", |(parent, _)| parent);
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
