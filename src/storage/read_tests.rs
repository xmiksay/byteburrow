//! Unit tests of the read API (`read.rs`).

use super::*;
use crate::entity::storage;
use futures_util::TryStreamExt;
use uuid::Uuid;

fn local(root: &std::path::Path) -> Storage {
    Storage::new(storage::Model {
        id: Uuid::from_u128(1),
        name: "t".into(),
        description: None,
        path: root.to_string_lossy().into_owned(),
        default_user: Uuid::from_u128(1),
        default_group: Uuid::from_u128(1),
        ignore_patterns: String::new(),
        ..Default::default()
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
async fn listing_hides_temp_files_ignored_names_when_share_bounded_and_resolves_symlinks() {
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
    let in_share = names(
        s.list_visible("share", &PathAccess::Share("share".into()))
            .await
            .expect("list"),
    );
    assert_eq!(
        in_share,
        [
            ("share/a.txt".to_string(), EntryType::File),
            ("share/inside".to_string(), EntryType::File),
        ]
    );
    // Bounded by the storage root (an owner), the symlink to `other` is a
    // directory and the ignored `.git` is listed; the temp file never is.
    let in_storage = names(
        s.list_visible("share", &PathAccess::Storage)
            .await
            .expect("list"),
    );
    assert_eq!(
        in_storage,
        [
            ("share/.git".to_string(), EntryType::Directory),
            ("share/a.txt".to_string(), EntryType::File),
            ("share/inside".to_string(), EntryType::File),
            ("share/out".to_string(), EntryType::Directory),
        ]
    );
    // A share of the storage root (`""`) is still a share: the access kind,
    // not the root, decides — its recipient never sees the ignored `.git`.
    let root_share = names(
        s.list_visible("share", &PathAccess::Share(String::new()))
            .await
            .expect("list"),
    );
    assert_eq!(
        root_share,
        [
            ("share/a.txt".to_string(), EntryType::File),
            ("share/inside".to_string(), EntryType::File),
            ("share/out".to_string(), EntryType::Directory),
        ]
    );
    // A listing through a symlinked directory keeps the requested path.
    let through = names(
        s.list_visible("share/out", &PathAccess::Storage)
            .await
            .expect("list"),
    );
    assert_eq!(
        through,
        [("share/out/secret.txt".to_string(), EntryType::File)]
    );
    assert_eq!(
        s.kind("share/out").await.expect("kind"),
        EntryType::Directory
    );
    assert_eq!(s.kind("share/inside").await.expect("kind"), EntryType::File);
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

#[tokio::test]
async fn share_bound_resolves_once_and_reports_missing_roots_as_none() {
    let root = scratch("bound");
    std::fs::create_dir_all(root.join("share")).expect("mkdir");
    std::fs::create_dir_all(root.join("other")).expect("mkdir");
    std::os::unix::fs::symlink(root.join("other"), root.join("share/out")).expect("symlink");
    let outside = scratch("bound_outside");
    std::fs::create_dir_all(&outside).expect("mkdir");
    std::os::unix::fs::symlink(&outside, root.join("escape")).expect("symlink");
    let s = local(&root);

    let bound = s
        .share_bound("share")
        .await
        .expect("bound")
        .expect("exists");
    assert!(s.resolves_under(&bound, "share/x").await.expect("inside"));
    assert!(!s.resolves_under(&bound, "share/out/x").await.expect("out"));
    assert!(s.share_bound("gone").await.expect("gone").is_none());
    assert!(s.share_bound("escape").await.expect("escape").is_none());
    std::fs::remove_dir_all(&root).ok();
    assert!(s.share_bound("share").await.expect("no storage").is_none());
    std::fs::remove_dir_all(&outside).ok();
}
