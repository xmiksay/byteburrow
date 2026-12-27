//! Backend-independent read API (ADR 0016, issue #90): `stat` + ranged byte
//! stream. Every content read the web layer serves — raw downloads, the
//! browsable index, public share links, DAV GET — goes through these two
//! calls, so a non-local backend (S3, #97) only has to implement them; no
//! handler touches a local filesystem path.
//!
//! The local backend keeps its rules here: paths resolve canonically inside
//! the storage root (a symlink leaving it is refused), and only regular files
//! are streamed — a FIFO, socket or device node is `NotFound`, never opened.

use super::{Storage, determine_content_type};
use crate::entity::entry::EntryType;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::Stream;
use std::io;
use std::ops::Range;
use std::pin::Pin;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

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
    /// Detected MIME type (by extension, else magic bytes); empty for
    /// anything but a regular file.
    pub content_type: &'static str,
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

/// Bytes read from a file without a known extension to sniff its type.
const SNIFF_LEN: u64 = 1024;

impl Storage {
    /// Kind, size, mtime, ETag and content type of `path`. `NotFound` when it
    /// does not exist; `PermissionDenied` when it resolves outside the root.
    pub async fn stat(&self, path: &str) -> io::Result<ObjectStat> {
        let (full_path, stat) = self.resolve_entry(path).await?;
        let content_type = if stat.entry_type == EntryType::File {
            match determine_content_type(&full_path, &[]) {
                "application/octet-stream" => {
                    let head = self.read_file_prefix(path, SNIFF_LEN).await?;
                    determine_content_type(&full_path, &head)
                }
                known => known,
            }
        } else {
            ""
        };
        Ok(ObjectStat {
            kind: stat.entry_type,
            size: stat.size,
            modified_at: stat.modified_at,
            etag: etag(stat.size, stat.modified_at),
            content_type,
        })
    }

    /// Stream `range` (byte offsets, end exclusive, clamped to the file) of
    /// the regular file at `path`.
    pub async fn read_range(&self, path: &str, range: Range<u64>) -> io::Result<ByteStream> {
        let full_path = self.resolve_safe_path(path).await?;
        // Checked before opening: opening a FIFO blocks until a writer comes.
        if !tokio::fs::metadata(&full_path).await?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "not a regular file",
            ));
        }
        let mut file = tokio::fs::File::open(&full_path).await?;
        file.seek(io::SeekFrom::Start(range.start)).await?;
        let len = range.end.saturating_sub(range.start);
        // 64 KiB chunks: the default 4 KiB means many small reads and frames
        // for every large download.
        Ok(Box::pin(tokio_util::io::ReaderStream::with_capacity(
            file.take(len),
            64 * 1024,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::storage;
    use futures_util::TryStreamExt;

    fn local(root: &std::path::Path) -> Storage {
        Storage::new(storage::Model {
            id: 1,
            name: "t".into(),
            description: None,
            path: root.to_string_lossy().into_owned(),
            default_user: 1,
            default_group: 1,
            ignore_patterns: String::new(),
        })
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "byteburrow_read_{tag}_{}_{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    async fn collect(s: ByteStream) -> Vec<u8> {
        s.try_fold(Vec::new(), |mut acc, chunk| async move {
            acc.extend_from_slice(&chunk);
            Ok(acc)
        })
        .await
        .expect("stream")
    }

    #[test]
    fn etag_is_quoted_size_and_mtime_micros() {
        let t = DateTime::from_timestamp(1, 65_000).expect("ts");
        assert_eq!(etag(255, t), "\"ff-f4281\"");
        // Sub-second rewrites change the tag; nanoseconds below a microsecond
        // do not (the DB keeps microseconds).
        let later = DateTime::from_timestamp(1, 66_000).expect("ts");
        assert_ne!(etag(255, t), etag(255, later));
        let same = DateTime::from_timestamp(1, 65_999).expect("ts");
        assert_eq!(etag(255, t), etag(255, same));
    }

    #[tokio::test]
    async fn stat_and_ranged_read_of_a_regular_file() {
        let root = scratch("range");
        std::fs::write(root.join("a.txt"), "hello world").expect("write");
        std::fs::write(root.join("noext"), b"%PDF-1.7").expect("write");
        let s = local(&root);

        let st = s.stat("a.txt").await.expect("stat");
        assert!(st.is_file());
        assert_eq!(st.size, 11);
        assert_eq!(st.content_type, "text/plain");
        assert_eq!(st.etag, etag(11, st.modified_at));
        // No extension: sniffed from the first bytes.
        assert_eq!(
            s.stat("noext").await.expect("stat").content_type,
            "application/pdf"
        );
        assert!(s.stat("").await.expect("root").is_dir());

        assert_eq!(
            collect(s.read_range("a.txt", 0..11).await.expect("read")).await,
            b"hello world"
        );
        assert_eq!(
            collect(s.read_range("a.txt", 6..9).await.expect("read")).await,
            b"wor"
        );
        // A range past the end is clamped by EOF.
        assert_eq!(
            collect(s.read_range("a.txt", 6..100).await.expect("read")).await,
            b"world"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[tokio::test]
    async fn refuses_escaping_symlinks_fifos_and_missing_paths() {
        let root = scratch("refuse");
        let outside = root.with_extension("secret");
        std::fs::write(&outside, "secret").expect("write");
        std::os::unix::fs::symlink(&outside, root.join("escape")).expect("symlink");
        let fifo = root.join("pipe");
        let ok = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(ok.success());
        let s = local(&root);

        let e = s.stat("escape").await.expect_err("escape");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert!(s.read_range("escape", 0..6).await.is_err());
        assert_eq!(
            s.stat("pipe").await.expect("stat fifo").kind,
            EntryType::Symlink
        );
        let e = s
            .read_range("pipe", 0..1)
            .await
            .err()
            .expect("fifo refused");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        let e = s.stat("missing").await.expect_err("missing");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_file(&outside).ok();
    }
}
