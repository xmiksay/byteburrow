//! Backend-independent read API (ADR 0016, issue #90): `stat` + ranged byte
//! stream. The file-byte responses — raw downloads, the browsable index,
//! public share links and DAV GET — go through these two calls and never
//! touch a local filesystem path. Not covered yet, and so further obligations
//! of a non-local backend (S3, #97): `read_file` (CalDAV/CardDAV REPORT),
//! `stat_entry` (PROPFIND) and `list_directory_fs` (DAV REPORT, and every
//! listing via [`Storage::list_visible`]).
//!
//! The local backend keeps its rules here: paths resolve canonically inside
//! the storage root (a symlink leaving it is refused), and only regular files
//! are streamed — a FIFO, socket or device node is `NotFound`, never opened.

use super::{DirectoryEntry, Storage, determine_content_type, is_temp_name};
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

    /// Stream `range` (byte offsets, end exclusive) of the regular file at
    /// `path`. `UnexpectedEof` when the file as opened is shorter than
    /// `range.end` (it shrank since the caller's `stat`), so a response
    /// planned from that stat is never cut short mid-body.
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

    /// The listing a reader is shown: [`Self::list_directory_fs`] without
    /// in-progress upload temp files and names matching the storage's ignore
    /// patterns (the DB rows never have them either), with each symlink
    /// reported as its target's kind, size and mtime — and dropped when it is
    /// broken or resolves outside `within` (a storage path: the storage root,
    /// or a share's root).
    pub async fn list_visible(&self, path: &str, within: &str) -> io::Result<Vec<DirectoryEntry>> {
        Ok(self
            .list_visible_links(path, within)
            .await?
            .into_iter()
            .map(|(e, _)| e)
            .collect())
    }

    /// [`Self::list_visible`], each entry paired with whether it is a symlink
    /// (reported as its target): a recursive walk must not descend into one —
    /// `loop -> .` would never end.
    pub async fn list_visible_links(
        &self,
        path: &str,
        within: &str,
    ) -> io::Result<Vec<(DirectoryEntry, bool)>> {
        let patterns = crate::ignore::parse_patterns(&self.model.ignore_patterns);
        let bound = self.resolve_safe_path(within).await?;
        let mut visible = Vec::new();
        for mut e in self.list_directory_fs(path).await? {
            let name = e.path.rsplit('/').next().unwrap_or_default();
            if is_temp_name(name) || crate::ignore::is_ignored(name, &patterns) {
                continue;
            }
            let link = e.entry_type == EntryType::Symlink;
            if link {
                let Ok((full, target)) = self.resolve_entry(&e.path).await else {
                    continue;
                };
                if !full.starts_with(&bound) || target.entry_type == EntryType::Symlink {
                    continue;
                }
                e.entry_type = target.entry_type;
                e.size = i64::try_from(target.size).unwrap_or(i64::MAX);
                e.modified_at = target.modified_at;
            }
            visible.push((e, link));
        }
        Ok(visible)
    }

    /// Whether storage path `path` resolves, following symlinks, inside
    /// storage path `root`. A path not created yet is judged by its deepest
    /// existing ancestor. Confines a share token to its subtree even when a
    /// symlink inside the share points elsewhere in the storage.
    pub async fn resolves_within(&self, root: &str, path: &str) -> io::Result<bool> {
        let bound = self.resolve_safe_path(root).await?;
        let mut probe = path.trim_matches('/');
        loop {
            match self.resolve_safe_path(probe).await {
                Ok(full) => return Ok(full.starts_with(&bound)),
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
        // A range past the end means the file shrank since its stat.
        let e = s.read_range("a.txt", 6..100).await.err().expect("shrunk");
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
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

    #[tokio::test]
    async fn listing_hides_temp_and_ignored_names_and_resolves_symlinks() {
        let root = scratch("visible");
        std::fs::create_dir_all(root.join("share/.git")).expect("mkdir");
        std::fs::create_dir_all(root.join("other")).expect("mkdir");
        std::fs::write(root.join("share/a.txt"), "a").expect("write");
        std::fs::write(root.join("share/.byteburrow-upload-x"), "t").expect("write");
        std::fs::write(root.join("other/secret.txt"), "secret").expect("write");
        std::os::unix::fs::symlink(root.join("share/a.txt"), root.join("share/inside"))
            .expect("symlink");
        std::os::unix::fs::symlink(root.join("other"), root.join("share/out")).expect("symlink");
        std::os::unix::fs::symlink(root.join("gone"), root.join("share/broken")).expect("symlink");
        let mut s = local(&root);
        s.model.ignore_patterns = ".git".into();

        let names = |v: Vec<DirectoryEntry>| {
            let mut n: Vec<(String, EntryType)> =
                v.into_iter().map(|e| (e.path, e.entry_type)).collect();
            n.sort_by(|a, b| a.0.cmp(&b.0));
            n
        };
        let in_share = names(s.list_visible("share", "share").await.expect("list"));
        assert_eq!(
            in_share,
            [
                ("share/a.txt".to_string(), EntryType::File),
                ("share/inside".to_string(), EntryType::File),
            ]
        );
        // Bounded by the storage root, the symlink to `other` is a directory.
        let in_storage = names(s.list_visible("share", "").await.expect("list"));
        assert!(in_storage.contains(&("share/out".to_string(), EntryType::Directory)));
        // Only the symlinks are flagged, so a walk never descends into one.
        let mut links: Vec<(String, bool)> = s
            .list_visible_links("share", "")
            .await
            .expect("list")
            .into_iter()
            .map(|(e, link)| (e.path, link))
            .collect();
        links.sort();
        assert_eq!(
            links,
            [
                ("share/a.txt".to_string(), false),
                ("share/inside".to_string(), true),
                ("share/out".to_string(), true),
            ]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[tokio::test]
    async fn resolves_within_follows_symlinks_and_missing_paths() {
        let root = scratch("within");
        std::fs::create_dir_all(root.join("share")).expect("mkdir");
        std::fs::create_dir_all(root.join("other")).expect("mkdir");
        std::fs::write(root.join("other/secret.txt"), "secret").expect("write");
        std::os::unix::fs::symlink(root.join("other"), root.join("share/out")).expect("symlink");
        let s = local(&root);

        assert!(s.resolves_within("share", "share").await.expect("root"));
        assert!(
            s.resolves_within("share", "share/new/x.txt")
                .await
                .expect("new")
        );
        assert!(
            !s.resolves_within("share", "share/out/secret.txt")
                .await
                .expect("out")
        );
        assert!(
            !s.resolves_within("share", "share/out/new.txt")
                .await
                .expect("out new")
        );
        assert!(
            s.resolves_within("", "share/out/secret.txt")
                .await
                .expect("storage")
        );
        let e = s
            .resolves_within("gone", "gone/x")
            .await
            .expect_err("no root");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        std::fs::remove_dir_all(&root).ok();
    }
}
