//! The S3 backend of the `Storage` API (ADR 0021) against an in-process fake
//! S3 server: the read API (stat, ranged reads), the write path (put with
//! streamed multipart upload, put_new, mkdir, rename/move, copy, remove)
//! and per-content GC — the DB rows as the tree, the bucket as the files'
//! bytes only: no directory marker is ever written (on the fake a marker
//! would be a directory on disk, so an empty folder must have none).

use crate::common::s3::FakeS3;
use crate::common::{make_user, runtime, test_db};
use byteburrow::entity::{entry, meta};
use byteburrow::storage::{Storage, WriteError};
use futures_util::StreamExt;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};
use std::io;

async fn s3_storage(db: &DatabaseConnection, s3: &FakeS3, prefix: &str) -> Storage {
    let owner = make_user(db, "s3", "pw").await;
    Storage::open(s3.make_storage(db, &owner, prefix).await, db)
}

async fn read_all(storage: &Storage, path: &str, range: std::ops::Range<u64>) -> Vec<u8> {
    let mut stream = storage.read_range(path, range).await.expect("read_range");
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.expect("chunk"));
    }
    out
}

async fn row(db: &DatabaseConnection, storage: &Storage, path: &str) -> Option<entry::Model> {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage.model.id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
}

fn io_kind(e: WriteError) -> io::ErrorKind {
    match e {
        WriteError::Io(e) => e.kind(),
        WriteError::Db(e) => panic!("db error: {e}"),
    }
}

#[test]
fn put_stat_and_ranged_reads_come_from_rows_and_objects() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "family").await;
        let body = b"%PDF-1.4 hello S3 world".to_vec();
        let written = storage
            .put_bytes(db, "docs/a b.pdf", &body)
            .await
            .expect("put");
        assert_eq!(
            written.hash.as_deref(),
            Some(Sha256::digest(&body).as_slice())
        );
        assert_eq!(s3.object("family/docs/a b.pdf"), Some(body.clone()));

        let stat = storage.stat("docs/a b.pdf").await.expect("stat");
        assert!(stat.is_file());
        assert_eq!(stat.size, body.len() as u64);
        assert_eq!(stat.content_type, "application/pdf");
        assert_eq!(stat.modified_at, written.modified_at);
        assert!(storage.stat("docs").await.expect("dir").is_dir());
        assert!(storage.stat("").await.expect("root").is_dir());
        let missing = storage.stat("docs/nope.pdf").await.expect_err("missing");
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);

        assert_eq!(
            read_all(&storage, "docs/a b.pdf", 0..body.len() as u64).await,
            body
        );
        assert_eq!(read_all(&storage, "docs/a b.pdf", 9..14).await, b"hello");
        assert!(read_all(&storage, "docs/a b.pdf", 3..3).await.is_empty());
        let eof = storage
            .read_range("docs/a b.pdf", 0..999)
            .await
            .err()
            .expect("past end");
        assert_eq!(eof.kind(), io::ErrorKind::UnexpectedEof);
        let listed = storage
            .list_visible("docs", &byteburrow::storage::PathAccess::Storage)
            .await
            .expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, "docs/a b.pdf");
        assert_eq!(
            storage
                .read_file_prefix("docs/a b.pdf", 4)
                .await
                .expect("head"),
            b"%PDF"
        );

        // An object without a row is invisible garbage: the rows are the tree.
        std::fs::write(s3.bucket_dir().join("family/stray.txt"), b"x").expect("stray");
        assert!(!storage.entry_exists("stray.txt").await);
        assert!(
            storage
                .list_visible("", &byteburrow::storage::PathAccess::Storage)
                .await
                .expect("root")
                .iter()
                .all(|e| e.path != "stray.txt")
        );

        let scan = storage.scan(db, "").await.expect_err("no scan");
        assert_eq!(io_kind(scan), io::ErrorKind::InvalidInput);
    });
}

#[test]
fn mkdir_writes_rows_only_and_a_file_in_the_way_is_refused() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "").await;
        storage.mkdir(db, "a/b/c").await.expect("mkdir");
        for dir in ["a", "a/b", "a/b/c"] {
            assert!(!s3.is_dir(dir), "{dir}: no marker");
            assert!(row(db, &storage, dir).await.expect("row").is_directory());
        }
        storage.mkdir(db, "a/b/c").await.expect("idempotent");
        storage.put_bytes(db, "f.txt", b"x").await.expect("put");
        let err = storage.mkdir(db, "f.txt").await.expect_err("a file");
        assert_eq!(io_kind(err), io::ErrorKind::AlreadyExists);
        let err = storage
            .put_bytes(db, "f.txt/inside", b"y")
            .await
            .expect_err("below a file");
        assert_eq!(io_kind(err), io::ErrorKind::NotADirectory);
        let err = storage
            .put_bytes(db, "a/b", b"y")
            .await
            .expect_err("onto a dir");
        assert_eq!(io_kind(err), io::ErrorKind::IsADirectory);

        // A row of the root itself (a root share inserts one) is not
        // listed as a nameless child of the root.
        let root = storage.ensure_entry(db, "").await.expect("root row");
        assert_eq!(root.path, "");
        let mut names: Vec<String> = storage
            .list_directory_fs("")
            .await
            .expect("list")
            .into_iter()
            .map(|e| e.path)
            .collect();
        names.sort();
        assert_eq!(names, ["a", "f.txt"]);
    });
}

#[test]
fn put_new_never_replaces_and_put_replaces_atomically() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "p").await;
        let one = futures_util::stream::iter([Ok::<_, io::Error>(&b"first"[..])]);
        storage
            .put_new(db, "scan.pdf", one, 100)
            .await
            .expect("put_new");
        let again = futures_util::stream::iter([Ok::<_, io::Error>(&b"second"[..])]);
        let err = storage
            .put_new(db, "scan.pdf", again, 100)
            .await
            .expect_err("exists");
        assert_eq!(io_kind(err), io::ErrorKind::AlreadyExists);
        assert_eq!(s3.object("p/scan.pdf").as_deref(), Some(&b"first"[..]));
        // A stray object without a row is garbage put_new may replace.
        std::fs::write(s3.bucket_dir().join("p/stray.pdf"), b"old").expect("stray");
        let fresh = futures_util::stream::iter([Ok::<_, io::Error>(&b"new"[..])]);
        storage
            .put_new(db, "stray.pdf", fresh, 100)
            .await
            .expect("garbage replaced");
        assert_eq!(s3.object("p/stray.pdf").as_deref(), Some(&b"new"[..]));

        storage
            .put_bytes(db, "scan.pdf", b"replaced")
            .await
            .expect("put");
        assert_eq!(s3.object("p/scan.pdf").as_deref(), Some(&b"replaced"[..]));
        let too_big = futures_util::stream::iter([Ok::<_, io::Error>(&b"0123456789"[..])]);
        let err = storage
            .put(db, "big.bin", too_big, 5)
            .await
            .expect_err("cap");
        assert_eq!(io_kind(err), io::ErrorKind::FileTooLarge);
        assert!(row(db, &storage, "big.bin").await.is_none());
        assert!(s3.object("p/big.bin").is_none());
    });
}

/// A large body streams into a multipart upload while it arrives (parts
/// reach the server before the body ends — it is never held whole), every
/// buffered part completes while the body stalls (a slow client must not
/// leave a part unpolled until it times out), and the object appears only
/// with the commit; a failing body aborts it.
#[test]
fn large_uploads_stream_as_multipart_and_failures_abort() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "big").await;
        let mib = vec![0x5Au8; 1024 * 1024];
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, io::Error>>(1);
        let body = tokio_stream_from(rx);
        let writer = {
            let (storage, db) = (storage.clone(), db.clone());
            tokio::spawn(async move {
                storage
                    .put(&db, "video.mp4", body, 4 * 1024 * 1024 * 1024)
                    .await
            })
        };
        // Three full 5 MiB parts and a bit, then the body stalls.
        for _ in 0..16 {
            tx.send(Ok(mib.clone())).await.expect("send");
        }
        let mut streamed = false;
        for _ in 0..200 {
            if s3.pending_parts() >= 3 {
                streamed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            streamed,
            "all buffered parts reach S3 while the body is still open"
        );
        assert!(
            s3.object("big/video.mp4").is_none(),
            "not visible before commit"
        );
        for _ in 0..2 {
            tx.send(Ok(mib.clone())).await.expect("send");
        }
        drop(tx);
        let written = writer.await.expect("join").expect("put");
        assert_eq!(written.size, 18 * 1024 * 1024);
        let mut whole = Sha256::new();
        for _ in 0..18 {
            whole.update(&mib);
        }
        assert_eq!(written.hash.as_deref(), Some(whole.finalize().as_slice()));
        assert_eq!(
            s3.object("big/video.mp4").map(|o| o.len()),
            Some(18 * 1024 * 1024)
        );
        assert!(s3.no_open_uploads().await, "completed");

        // A body failing after two parts: nothing committed, upload aborted.
        let mut chunks: Vec<Result<Vec<u8>, io::Error>> =
            (0..11).map(|_| Ok(mib.clone())).collect();
        chunks.push(Err(io::Error::other("client went away")));
        let err = storage
            .put(
                db,
                "broken.mp4",
                futures_util::stream::iter(chunks),
                4 * 1024 * 1024 * 1024,
            )
            .await
            .expect_err("body error");
        assert!(matches!(err, WriteError::Io(_)));
        assert!(row(db, &storage, "broken.mp4").await.is_none());
        assert!(s3.object("big/broken.mp4").is_none());
        assert!(
            s3.no_open_uploads().await,
            "the multipart upload was aborted"
        );
    });
}

fn tokio_stream_from(
    mut rx: tokio::sync::mpsc::Receiver<Result<Vec<u8>, io::Error>>,
) -> impl futures_util::Stream<Item = Result<Vec<u8>, io::Error>> + Unpin + Send + 'static {
    Box::pin(futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx)))
}

#[test]
fn rename_moves_objects_keeps_row_ids_and_retries_after_a_failure() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "r").await;
        storage
            .put_bytes(db, "album/a.jpg", b"aaa")
            .await
            .expect("a");
        storage
            .put_bytes(db, "album/sub/b.txt", b"bbb")
            .await
            .expect("b");
        storage
            .put_bytes(db, "album/z.txt", b"zzz")
            .await
            .expect("z");
        let album_id = row(db, &storage, "album").await.expect("album").id;
        let a_id = row(db, &storage, "album/a.jpg").await.expect("a").id;

        // A file rename (new extension: re-typed from its bytes).
        storage
            .rename(db, "album/z.txt", "album/z.md", false)
            .await
            .expect("rename");
        assert_eq!(s3.object("r/album/z.md").as_deref(), Some(&b"zzz"[..]));
        assert!(s3.object("r/album/z.txt").is_none(), "old key deleted");
        let err = storage
            .rename(db, "album/a.jpg", "album/z.md", false)
            .await
            .expect_err("taken");
        assert_eq!(io_kind(err), io::ErrorKind::AlreadyExists);

        // A failing copy (the last object vanished from the bucket): the
        // move is rolled back, the stray copies at the destination removed.
        let z = s3.bucket_dir().join("r/album/z.md");
        std::fs::remove_file(&z).expect("lose an object");
        storage
            .rename(db, "album", "moved", false)
            .await
            .expect_err("copy fails");
        assert_eq!(
            row(db, &storage, "album").await.expect("old state").id,
            album_id
        );
        assert!(row(db, &storage, "moved").await.is_none());
        assert!(
            s3.object("r/moved/a.jpg").is_none(),
            "stray copy cleaned up"
        );
        assert_eq!(s3.object("r/album/a.jpg").as_deref(), Some(&b"aaa"[..]));

        // Retried once the object is back: it moves, ids and all.
        std::fs::write(&z, b"zzz").expect("restore");
        storage
            .rename(db, "album", "moved", false)
            .await
            .expect("retry");
        let moved = row(db, &storage, "moved").await.expect("moved");
        assert_eq!(moved.id, album_id, "the row keeps its id");
        assert_eq!(row(db, &storage, "moved/a.jpg").await.expect("a").id, a_id);
        assert_eq!(s3.object("r/moved/sub/b.txt").as_deref(), Some(&b"bbb"[..]));
        assert!(row(db, &storage, "album").await.is_none());
        assert!(
            s3.keys().iter().all(|k| !k.starts_with("r/album/")),
            "{:?}",
            s3.keys()
        );

        // Overwrite: the destination is replaced (failures: s3_overwrite).
        storage
            .put_bytes(db, "target.txt", b"old")
            .await
            .expect("target");
        storage.put_bytes(db, "src.txt", b"new").await.expect("src");
        storage
            .rename(db, "src.txt", "target.txt", true)
            .await
            .expect("overwrite");
        assert_eq!(s3.object("r/target.txt").as_deref(), Some(&b"new"[..]));
        assert!(row(db, &storage, "src.txt").await.is_none());
    });
}

#[test]
fn copy_duplicates_objects_with_hashes_and_remove_collects_content() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "c").await;
        let unique = format!("copy me {}", uuid::Uuid::new_v4());
        storage
            .put_bytes(db, "d/one.txt", unique.as_bytes())
            .await
            .expect("put");
        storage.mkdir(db, "d/empty").await.expect("mkdir");
        storage.copy(db, "d", "e", false).await.expect("copy");
        assert_eq!(s3.object("c/e/one.txt").as_deref(), Some(unique.as_bytes()));
        assert!(!s3.is_dir("c/e/empty"), "no marker");
        assert!(storage.stat("e/empty").await.expect("copied dir").is_dir());
        let hash = Sha256::digest(unique.as_bytes()).to_vec();
        let copied = row(db, &storage, "e/one.txt").await.expect("copied row");
        assert_eq!(copied.hash.as_deref(), Some(hash.as_slice()));
        assert_ne!(
            copied.id,
            row(db, &storage, "d/one.txt").await.expect("src").id
        );

        // Per-content data stays while a copy references it, goes with the last.
        meta::Entity::insert(meta::ActiveModel {
            hash: Set(hash.clone()),
            tags: Set(vec![]),
            keywords: Set(vec![]),
            custom: Set(serde_json::json!({})),
        })
        .exec(db)
        .await
        .expect("meta");
        storage.remove(db, "d").await.expect("remove d");
        assert!(s3.object("c/d/one.txt").is_none());
        assert!(row(db, &storage, "d/empty").await.is_none());
        assert!(
            meta::Entity::find_by_id(hash.clone())
                .one(db)
                .await
                .expect("q")
                .is_some()
        );
        storage.remove(db, "e/one.txt").await.expect("remove copy");
        assert!(
            meta::Entity::find_by_id(hash)
                .one(db)
                .await
                .expect("q")
                .is_none()
        );
        assert!(s3.object("c/e/one.txt").is_none());
        let gone = storage.remove(db, "e/one.txt").await.expect_err("gone");
        assert_eq!(io_kind(gone), io::ErrorKind::NotFound);
    });
}

/// Folders are rows only: an empty folder lists and stats; copy, rename and
/// remove of a subtree move only its files' objects and write no marker;
/// a marker another tool left in the bucket is ignored.
#[test]
fn folders_are_rows_only_and_stray_markers_are_ignored() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "fo").await;
        storage.mkdir(db, "f/empty").await.expect("mkdir");
        storage.mkdir(db, "f/sub/deep").await.expect("mkdir deep");
        storage.put_bytes(db, "f/a.txt", b"a").await.expect("a");
        storage.put_bytes(db, "f/sub/b.txt", b"b").await.expect("b");
        assert!(storage.stat("f/empty").await.expect("stat").is_dir());
        let names: Vec<String> = storage
            .list_visible("f", &byteburrow::storage::PathAccess::Storage)
            .await
            .expect("list")
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert!(names.contains(&"f/empty".to_string()), "{names:?}");
        assert!(!s3.is_dir("fo/f/empty") && !s3.is_dir("fo/f/sub/deep"));
        // A marker (`fo/stray/`, on the fake a directory) no row claims.
        std::fs::create_dir_all(s3.bucket_dir().join("fo/stray")).expect("marker");
        assert!(!storage.entry_exists("stray").await);
        storage
            .mkdir(db, "stray")
            .await
            .expect("mkdir over a marker");

        storage.copy(db, "f", "c", false).await.expect("copy");
        assert_eq!(s3.object("fo/c/a.txt").as_deref(), Some(&b"a"[..]));
        assert_eq!(s3.object("fo/c/sub/b.txt").as_deref(), Some(&b"b"[..]));
        assert!(!s3.is_dir("fo/c/empty") && !s3.is_dir("fo/c/sub/deep"));
        assert!(storage.stat("c/sub/deep").await.expect("copied").is_dir());

        storage.rename(db, "c", "m", false).await.expect("rename");
        assert_eq!(s3.object("fo/m/sub/b.txt").as_deref(), Some(&b"b"[..]));
        assert!(s3.keys().iter().all(|k| !k.starts_with("fo/c/")));
        assert!(!s3.is_dir("fo/m/empty") && !s3.is_dir("fo/m/sub/deep"));
        assert!(storage.stat("m/empty").await.expect("moved").is_dir());

        storage.remove(db, "m").await.expect("remove");
        assert!(s3.keys().iter().all(|k| !k.starts_with("fo/m/")));
        assert!(row(db, &storage, "m/sub/deep").await.is_none());
        assert_eq!(
            s3.keys(),
            ["fo/f/a.txt", "fo/f/sub/b.txt"],
            "only files are objects"
        );
    });
}
