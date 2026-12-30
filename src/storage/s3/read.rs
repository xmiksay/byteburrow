//! The read side of an S3 storage: the tree from the `entry` rows (ADR 0021
//! decision 4), the bytes from ranged `GET`s.

use chrono::{DateTime, Utc};
use futures_util::{StreamExt, TryStreamExt};
use object_store::{GetOptions, GetRange, ObjectStore};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use std::io;
use std::ops::Range;
use std::path::PathBuf;

use super::client::io_err;
use crate::entity::entry::{self, EntryType};
use crate::storage::read::{ByteStream, ObjectStat, etag};
use crate::storage::rows::{find_row, norm};
use crate::storage::{DirectoryEntry, EntryStat, SNIFF_LEN, Storage, detect, is_temp_name};

/// The virtual, `/`-rooted location of storage path `path`: what share
/// bounds are compared on — no symlinks, so confinement is lexical (paths
/// reach the storage without `.`/`..` segments, `web::safe_path`).
pub(crate) fn lexical(path: &str) -> PathBuf {
    PathBuf::from("/").join(norm(path))
}

fn not_found() -> io::Error {
    io::Error::from(io::ErrorKind::NotFound)
}

/// The stat of an entry from its row (`None`: the storage root).
fn stat_of(row: Option<&entry::Model>) -> EntryStat {
    match row {
        None => EntryStat {
            entry_type: EntryType::Directory,
            size: 0,
            modified_at: DateTime::<Utc>::UNIX_EPOCH,
            created_at: None,
        },
        Some(row) => EntryStat {
            entry_type: row.entry_type,
            size: u64::try_from(row.size).unwrap_or(0),
            modified_at: row.modified_at,
            created_at: Some(row.created_at),
        },
    }
}

impl Storage {
    /// The row at `path` (`None` for the storage root, which has none);
    /// `NotFound` when there is no such entry.
    async fn s3_row(&self, path: &str) -> io::Result<Option<entry::Model>> {
        let rel = norm(path);
        if rel.is_empty() {
            return Ok(None);
        }
        if is_temp_name(rel) {
            return Err(not_found());
        }
        find_row(self.s3_db()?, self.model.id, rel)
            .await
            .map_err(io::Error::other)?
            .map(Some)
            .ok_or_else(not_found)
    }

    pub(crate) async fn s3_stat_entry(&self, path: &str) -> io::Result<EntryStat> {
        Ok(stat_of(self.s3_row(path).await?.as_ref()))
    }

    /// [`Storage::stat`] of an S3 storage: the row; its stored type (or,
    /// never expected for a row ByteBurrow wrote, detected from the bytes).
    pub(crate) async fn s3_stat(&self, path: &str) -> io::Result<ObjectStat> {
        let row = self.s3_row(path).await?;
        let stat = stat_of(row.as_ref());
        let content_type = match (&row, stat.entry_type) {
            (Some(row), EntryType::File) => match &row.content_type {
                Some(t) => t.clone(),
                None => {
                    let head = self.s3_head(norm(path), stat.size, SNIFF_LEN).await?;
                    detect(path, &head).to_string()
                }
            },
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

    /// The children of directory `path`, from the rows.
    pub(crate) async fn s3_list(&self, path: &str) -> io::Result<Vec<DirectoryEntry>> {
        let db = self.s3_db()?;
        let query = entry::Entity::find().filter(entry::Column::StorageId.eq(self.model.id));
        let query = match self.s3_row(path).await? {
            // A row of the root itself (path "", which `ensure_entry("")`
            // inserts for a root share) is no child of it.
            None => query
                .filter(entry::Column::ParentId.is_null())
                .filter(entry::Column::Path.ne("")),
            Some(dir) if dir.entry_type == EntryType::Directory => {
                query.filter(entry::Column::ParentId.eq(dir.id))
            }
            Some(_) => return Err(io::Error::from(io::ErrorKind::NotADirectory)),
        };
        let rows = query.all(db).await.map_err(io::Error::other)?;
        Ok(rows.into_iter().map(DirectoryEntry::from).collect())
    }

    /// Stream `range` of the file at `path`; `UnexpectedEof` when the file
    /// (row or object) is shorter than `range.end`.
    pub(crate) async fn s3_read_range(
        &self,
        path: &str,
        range: Range<u64>,
    ) -> io::Result<ByteStream> {
        let row = self.s3_row(path).await?.ok_or_else(not_found)?;
        if !row.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "not a regular file",
            ));
        }
        if u64::try_from(row.size).unwrap_or(0) < range.end {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "file changed since stat",
            ));
        }
        if range.is_empty() {
            return Ok(Box::pin(futures_util::stream::empty()));
        }
        self.s3_get(&row.path, range).await
    }

    /// `GET` of `range` (not empty) of the object of storage path `rel`.
    async fn s3_get(&self, rel: &str, range: Range<u64>) -> io::Result<ByteStream> {
        let client = self.s3_client()?;
        let options = GetOptions {
            range: Some(GetRange::Bounded(range.clone())),
            ..Default::default()
        };
        let result = client
            .store()
            .get_opts(&client.path(rel), options)
            .await
            .map_err(io_err)?;
        if result.meta.size < range.end {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "object shorter than its entry",
            ));
        }
        Ok(result.into_stream().map_err(io_err).boxed())
    }

    /// At most `max` leading bytes of the `size`-byte object of `rel`
    /// (no row lookup: usable inside a write transaction).
    pub(crate) async fn s3_head(&self, rel: &str, size: u64, max: u64) -> io::Result<Vec<u8>> {
        let len = size.min(max);
        if len == 0 {
            return Ok(Vec::new());
        }
        collect(self.s3_get(rel, 0..len).await?).await
    }

    pub(crate) async fn s3_read_file_prefix(&self, path: &str, max: u64) -> io::Result<Vec<u8>> {
        let stat = self.s3_stat_entry(path).await?;
        if stat.entry_type != EntryType::File {
            return Err(io::Error::from(io::ErrorKind::IsADirectory));
        }
        self.s3_head(norm(path), stat.size, max).await
    }

    pub(crate) async fn s3_read_file(&self, path: &str) -> io::Result<Vec<u8>> {
        let size = self.s3_stat_entry(path).await?.size;
        collect(self.s3_read_range(path, 0..size).await?).await
    }

    /// [`Storage::share_bound`]: the share root's virtual location while an
    /// entry exists there.
    pub(crate) async fn s3_share_bound(&self, root: &str) -> io::Result<Option<PathBuf>> {
        match self.s3_row(root).await {
            Ok(_) => Ok(Some(lexical(root))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

async fn collect(mut stream: ByteStream) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_bounds_compare_whole_segments() {
        assert!(lexical("a/b/c").starts_with(lexical("a/b")));
        assert!(!lexical("a/bc").starts_with(lexical("a/b")));
        assert!(lexical("x").starts_with(lexical("")));
        assert_eq!(lexical("/a/"), PathBuf::from("/a"));
    }
}
