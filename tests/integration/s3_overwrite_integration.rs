//! Edge cases of the S3 write path (ADR 0021 decision 5): an overwriting
//! rename/copy (WebDAV `Overwrite: T`) keeps the destination when it fails
//! and succeeds on a retry, a copy carries the bytes of a concurrent
//! replace with its hash, `a//b` paths are refused, and a put whose target
//! cannot take it is refused before its body is read.

use crate::common::locks::{backend_pid, own_pool, wait_blocked_by};
use crate::common::s3::FakeS3;
use crate::common::{make_user, runtime, test_db};
use byteburrow::entity::entry;
use byteburrow::storage::{Storage, WriteError};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    Statement, TransactionTrait,
};
use sha2::{Digest, Sha256};
use std::io;

async fn s3_storage(db: &DatabaseConnection, s3: &FakeS3, prefix: &str) -> Storage {
    let owner = make_user(db, "s3ow", "pw").await;
    Storage::open(s3.make_storage(db, &owner, prefix).await, db)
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

/// No set-aside copies are left in the bucket.
fn no_aside(s3: &FakeS3) -> bool {
    s3.keys()
        .iter()
        .all(|k| !k.contains(".byteburrow-upload-ow-"))
}

#[test]
fn a_failed_overwriting_move_keeps_the_destination_and_a_retry_replaces_it() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "ow").await;
        for (path, body) in [
            ("t/x.txt", &b"old x"[..]),
            ("t/only.txt", b"only"),
            ("s/x.txt", b"new x"),
            ("s/y.txt", b"new y"),
        ] {
            storage.put_bytes(db, path, body).await.expect("put");
        }
        let t_id = row(db, &storage, "t").await.expect("t").id;
        let only_id = row(db, &storage, "t/only.txt").await.expect("only").id;

        // The copy fails (a source object vanished): the destination keeps
        // its rows and its objects, the source stays where it was.
        let y = s3.bucket_dir().join("ow/s/y.txt");
        std::fs::remove_file(&y).expect("lose an object");
        storage
            .rename(db, "s", "t", true)
            .await
            .expect_err("copy fails");
        assert_eq!(row(db, &storage, "t").await.expect("t kept").id, t_id);
        assert_eq!(
            row(db, &storage, "t/only.txt").await.expect("kept").id,
            only_id
        );
        assert_eq!(s3.object("ow/t/x.txt").as_deref(), Some(&b"old x"[..]));
        assert_eq!(s3.object("ow/t/only.txt").as_deref(), Some(&b"only"[..]));
        assert!(s3.object("ow/t/y.txt").is_none(), "no stray copy");
        assert!(row(db, &storage, "s/x.txt").await.is_some());
        assert!(no_aside(&s3), "{:?}", s3.keys());

        // Retried once the object is back: the destination is replaced.
        std::fs::write(&y, b"new y").expect("restore");
        storage.rename(db, "s", "t", true).await.expect("retry");
        assert_eq!(s3.object("ow/t/x.txt").as_deref(), Some(&b"new x"[..]));
        assert_eq!(s3.object("ow/t/y.txt").as_deref(), Some(&b"new y"[..]));
        assert!(s3.object("ow/t/only.txt").is_none(), "replaced, not merged");
        assert!(row(db, &storage, "t/only.txt").await.is_none());
        assert!(row(db, &storage, "s").await.is_none());
        assert!(s3.keys().iter().all(|k| !k.starts_with("ow/s/")));
        assert!(no_aside(&s3), "{:?}", s3.keys());

        // A directory replaces a file (keys `k` and `k/…` never coexist).
        storage.put_bytes(db, "k", b"a file").await.expect("k");
        storage.put_bytes(db, "kd/in.txt", b"in").await.expect("kd");
        storage
            .rename(db, "kd", "k", true)
            .await
            .expect("dir over file");
        assert!(row(db, &storage, "k").await.expect("k").is_directory());
        assert_eq!(s3.object("ow/k/in.txt").as_deref(), Some(&b"in"[..]));
        assert!(no_aside(&s3));
    });
}

#[test]
fn a_failed_overwriting_copy_keeps_the_destination() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "oc").await;
        storage
            .put_bytes(db, "dst.txt", b"keep me")
            .await
            .expect("dst");
        storage
            .put_bytes(db, "src.txt", b"copy me")
            .await
            .expect("src");
        let dst_id = row(db, &storage, "dst.txt").await.expect("dst").id;
        let src = s3.bucket_dir().join("oc/src.txt");
        std::fs::remove_file(&src).expect("lose the source object");
        storage
            .copy(db, "src.txt", "dst.txt", true)
            .await
            .expect_err("copy fails");
        assert_eq!(row(db, &storage, "dst.txt").await.expect("kept").id, dst_id);
        assert_eq!(s3.object("oc/dst.txt").as_deref(), Some(&b"keep me"[..]));
        assert!(no_aside(&s3), "{:?}", s3.keys());

        std::fs::write(&src, b"copy me").expect("restore");
        storage
            .copy(db, "src.txt", "dst.txt", true)
            .await
            .expect("retry");
        let copied = row(db, &storage, "dst.txt").await.expect("copied");
        assert_eq!(
            copied.hash.as_deref(),
            Some(Sha256::digest(b"copy me").as_slice())
        );
        assert_eq!(s3.object("oc/dst.txt").as_deref(), Some(&b"copy me"[..]));
        assert!(no_aside(&s3));
    });
}

/// A copy that starts while a replace of its source is in flight (row
/// locked, new bytes already at the key) waits for it and records the new
/// hash and size — never the old row's over the new bytes.
#[test]
fn a_copy_waits_for_a_replace_of_its_source() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "race").await;
        storage.put_bytes(db, "src.txt", b"old").await.expect("src");
        let new = b"new and longer";
        let new_hash = Sha256::digest(new).to_vec();

        let replace = db.begin().await.expect("begin");
        replace
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE entry SET hash = $3, size = $4 WHERE storage_id = $1 AND path = $2",
                [
                    storage.model.id.into(),
                    "src.txt".into(),
                    new_hash.clone().into(),
                    (new.len() as i64).into(),
                ],
            ))
            .await
            .expect("replace row");
        std::fs::write(s3.bucket_dir().join("race/src.txt"), new).expect("new bytes");

        let copy = {
            let (storage, db) = (storage.clone(), db.clone());
            tokio::spawn(async move { storage.copy(&db, "src.txt", "dst.txt", false).await })
        };
        wait_blocked_by(db, backend_pid(&replace).await).await;
        assert!(!copy.is_finished(), "the copy waits for the replace");
        replace.commit().await.expect("commit replace");
        copy.await.expect("join").expect("copy");
        let dst = row(db, &storage, "dst.txt").await.expect("dst");
        assert_eq!(dst.hash, Some(new_hash));
        assert_eq!(dst.size, new.len() as i64);
        assert_eq!(s3.object("race/dst.txt").as_deref(), Some(&new[..]));
    });
}

#[test]
fn empty_segments_are_refused_and_misplaced_puts_never_read_the_body() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "seg").await;
        storage.put_bytes(db, "a/b", b"live").await.expect("a/b");
        let err = storage.put_bytes(db, "a//b", b"x").await.expect_err("a//b");
        assert_eq!(io_kind(err), io::ErrorKind::InvalidInput);
        let err = storage.mkdir(db, "x//y").await.expect_err("mkdir");
        assert_eq!(io_kind(err), io::ErrorKind::InvalidInput);
        let err = storage
            .rename(db, "a/b", "c//d", false)
            .await
            .expect_err("rename");
        assert_eq!(io_kind(err), io::ErrorKind::InvalidInput);
        let err = storage
            .copy(db, "a/b", "c//d", false)
            .await
            .expect_err("copy");
        assert_eq!(io_kind(err), io::ErrorKind::InvalidInput);
        assert_eq!(s3.object("seg/a/b").as_deref(), Some(&b"live"[..]));

        // A body that fails when read: the refusal comes before it.
        let unread = || futures_util::stream::iter([Err::<&[u8], _>(io::Error::other("read"))]);
        let err = storage
            .put(db, "a", unread(), 100)
            .await
            .expect_err("onto a dir");
        assert_eq!(io_kind(err), io::ErrorKind::IsADirectory);
        let err = storage
            .put(db, "a/b/c", unread(), 100)
            .await
            .expect_err("below a file");
        assert_eq!(io_kind(err), io::ErrorKind::NotADirectory);
        let err = storage
            .put_new(db, "a/b", unread(), 100)
            .await
            .expect_err("exists");
        assert_eq!(io_kind(err), io::ErrorKind::AlreadyExists);
        assert!(s3.no_open_uploads().await);
    });
}

/// An overwriting move onto a destination whose row exists takes the
/// destination's advisory lock too — the one a pending cleanup of a removed
/// path below it holds while it deletes objects — so the cleanup can never
/// delete an object the move just copied there.
#[test]
fn an_overwriting_move_waits_for_a_cleanup_below_its_destination() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "lk").await;
        storage.put_bytes(db, "t/x.txt", b"old").await.expect("t");
        storage.put_bytes(db, "s/x.txt", b"new").await.expect("s");

        // What `s3_cleanup` takes for `t/x.txt`: its lock and its ancestors'.
        let cleanup = db.begin().await.expect("begin");
        for path in ["t", "t/x.txt"] {
            cleanup
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "SELECT pg_advisory_xact_lock(hashtextextended($1, 1))",
                    [format!("{}:{path}", storage.model.id).into()],
                ))
                .await
                .expect("lock");
        }
        let mv = {
            let (storage, db) = (storage.clone(), db.clone());
            tokio::spawn(async move { storage.rename(&db, "s", "t", true).await })
        };
        wait_blocked_by(db, backend_pid(&cleanup).await).await;
        assert!(!mv.is_finished(), "the move waits for the cleanup");
        cleanup.commit().await.expect("release");
        mv.await.expect("join").expect("move");
        assert_eq!(s3.object("lk/t/x.txt").as_deref(), Some(&b"new"[..]));

        // A copy onto an existing destination waits the same way.
        storage.put_bytes(db, "c.txt", b"copy").await.expect("c");
        storage.put_bytes(db, "f.txt", b"old f").await.expect("f");
        let cleanup = db.begin().await.expect("begin");
        cleanup
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 1))",
                [format!("{}:f.txt", storage.model.id).into()],
            ))
            .await
            .expect("lock");
        let cp = {
            let (storage, db) = (storage.clone(), db.clone());
            tokio::spawn(async move { storage.copy(&db, "c.txt", "f.txt", true).await })
        };
        wait_blocked_by(db, backend_pid(&cleanup).await).await;
        assert!(!cp.is_finished(), "the copy waits for the cleanup");
        cleanup.commit().await.expect("release");
        cp.await.expect("join").expect("copy");
        assert_eq!(s3.object("lk/f.txt").as_deref(), Some(&b"copy"[..]));
    });
}

/// A crash between setting the destination aside and the end of the move's
/// transaction leaves the destination's rows (rolled back) with their
/// objects only under the temp prefix. The startup recovery puts back each
/// object whose row still carries its hash and keeps (logs) the rest.
#[test]
fn startup_recovery_restores_objects_set_aside_before_a_crash() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "rc").await;
        storage
            .put_bytes(db, "t/x y.txt", b"old x")
            .await
            .expect("x");
        storage.put_bytes(db, "u.txt", b"live u").await.expect("u");
        let bucket = s3.bucket_dir();
        let root = bucket.join("rc/.byteburrow-upload-ow-crashed");
        std::fs::create_dir_all(root.join("t")).expect("aside dir");
        // Set aside: moved off its key, its marker gone.
        std::fs::rename(bucket.join("rc/t/x y.txt"), root.join("t/x y.txt")).expect("aside");
        // Not claimed: the row has other bytes, or there is no row.
        std::fs::write(root.join("u.txt"), b"stale u").expect("stale");
        std::fs::write(root.join("gone.txt"), b"gone").expect("gone");
        assert!(s3.object("rc/t/x y.txt").is_none());

        let restored = storage.s3_recover_asides(db).await.expect("recover");
        assert_eq!(restored, 1);
        assert_eq!(s3.object("rc/t/x y.txt").as_deref(), Some(&b"old x"[..]));
        assert_eq!(s3.object("rc/u.txt").as_deref(), Some(&b"live u"[..]));
        let left: Vec<String> = s3
            .keys()
            .into_iter()
            .filter(|k| k.contains(".byteburrow-upload-ow-"))
            .collect();
        assert_eq!(
            left,
            [
                "rc/.byteburrow-upload-ow-crashed/gone.txt",
                "rc/.byteburrow-upload-ow-crashed/u.txt"
            ],
            "unclaimed objects are kept"
        );
        assert_eq!(
            storage.s3_recover_asides(db).await.expect("again"),
            0,
            "idempotent"
        );
    });
}

/// The destination record a set-aside root of a directory holds.
const DEST_RECORD: &str = ".byteburrow-upload-dest";

/// The markers of the overwritten destination directory the set-aside root
/// records and of every directory row below it — all deleted when it was
/// set aside — are written again (the rows are the tree). An object that
/// fails to restore is logged and skipped, the others restored; the record
/// stays until everything succeeded, so the next start retries.
#[test]
fn startup_recovery_rewrites_markers_and_skips_a_failing_object() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "rm").await;
        storage
            .put_bytes(db, "t/a/x.txt", b"old x")
            .await
            .expect("x");
        storage.put_bytes(db, "t/b.txt", b"old b").await.expect("b");
        storage.mkdir(db, "t/e").await.expect("t/e");
        storage.mkdir(db, "t/a/f").await.expect("t/a/f");
        let bucket = s3.bucket_dir();
        let root = bucket.join("rm/.byteburrow-upload-ow-crashed");
        std::fs::create_dir_all(root.join("t/a")).expect("aside dir");
        std::fs::write(root.join(DEST_RECORD), "t").expect("record");
        // Set aside: the objects moved off their keys, every marker of
        // `t` and below deleted (`s3s-fs` keeps markers as directories).
        std::fs::rename(bucket.join("rm/t/a/x.txt"), root.join("t/a/x.txt")).expect("x aside");
        std::fs::rename(bucket.join("rm/t/b.txt"), root.join("t/b.txt")).expect("b aside");
        for dir in ["rm/t/a/f", "rm/t/e", "rm/t/a", "rm/t"] {
            std::fs::remove_dir(bucket.join(dir)).expect("marker gone");
        }
        // `t/b.txt` cannot be read now (a transient failure).
        let b = "rm/.byteburrow-upload-ow-crashed/t/b.txt".to_string();
        s3.faults
            .failing_gets
            .lock()
            .expect("faults")
            .insert(b.clone());

        let restored = storage.s3_recover_asides(db).await.expect("recover");
        assert_eq!(restored, 1, "the failing object does not stop the other");
        assert_eq!(s3.object("rm/t/a/x.txt").as_deref(), Some(&b"old x"[..]));
        for dir in ["rm/t", "rm/t/a", "rm/t/e", "rm/t/a/f"] {
            assert!(s3.is_dir(dir), "{dir} marker rewritten");
        }
        assert!(s3.object("rm/t/b.txt").is_none());
        assert!(root.join(DEST_RECORD).is_file(), "kept for the retry");

        s3.faults.failing_gets.lock().expect("faults").remove(&b);
        let restored = storage.s3_recover_asides(db).await.expect("retry");
        assert_eq!(restored, 1, "retried at the next start");
        assert_eq!(s3.object("rm/t/b.txt").as_deref(), Some(&b"old b"[..]));
        assert!(no_aside(&s3), "{:?}", s3.keys());
    });
}

/// A destination of only empty directories leaves no object behind, only
/// its record: the recovery rewrites its markers from the rows and drops
/// the record — the recorded directory's own marker too, checked on a leaf
/// (`s3s-fs` would imply the marker of a directory that has a child).
#[test]
fn startup_recovery_rewrites_the_markers_of_an_empty_destination() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "re").await;
        storage.mkdir(db, "t/e/f").await.expect("t/e/f");
        storage.mkdir(db, "t/l").await.expect("t/l");
        let bucket = s3.bucket_dir();
        let nested = bucket.join("re/.byteburrow-upload-ow-crashed");
        let leaf = bucket.join("re/.byteburrow-upload-ow-leaf");
        for (root, record) in [(&nested, "t/e"), (&leaf, "t/l")] {
            std::fs::create_dir_all(root).expect("aside dir");
            std::fs::write(root.join(DEST_RECORD), record).expect("record");
        }
        for dir in ["re/t/e/f", "re/t/e", "re/t/l"] {
            std::fs::remove_dir(bucket.join(dir)).expect("marker gone");
        }
        assert!(!s3.is_dir("re/t/l"));

        let restored = storage.s3_recover_asides(db).await.expect("recover");
        assert_eq!(restored, 0, "no object to restore");
        for dir in ["re/t/e", "re/t/e/f", "re/t/l"] {
            assert!(s3.is_dir(dir), "{dir} marker rewritten");
        }
        for root in [&nested, &leaf] {
            assert!(!root.join(DEST_RECORD).exists(), "the record is dropped");
        }
    });
}

/// The record a real overwriting move writes names the destination itself,
/// whatever order its deleted rows come back in — here a destination whose
/// rows were all rewritten by a rename. The move fails (a source object is
/// gone) and so does the restore of the destination's file, so the
/// set-aside root and its record stay, as after a crash; the recovery then
/// puts everything back, the markers of the empty subdirectories included.
#[test]
fn an_overwriting_move_records_its_destination() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "rr").await;
        storage
            .put_bytes(db, "u/a/x.txt", b"old x")
            .await
            .expect("x");
        storage.mkdir(db, "u/a/b").await.expect("u/a/b");
        storage.mkdir(db, "u/e").await.expect("u/e");
        storage.rename(db, "u", "t", false).await.expect("u -> t");
        storage.put_bytes(db, "s/y.txt", b"new y").await.expect("y");
        std::fs::remove_file(s3.bucket_dir().join("rr/s/y.txt")).expect("lose y");
        s3.faults
            .failing_copies
            .lock()
            .expect("faults")
            .insert("rr/t/a/x.txt".into());

        storage
            .rename(db, "s", "t", true)
            .await
            .expect_err("the copy fails");
        let record = s3
            .keys()
            .into_iter()
            .find(|k| k.starts_with("rr/.byteburrow-upload-ow-") && k.ends_with(DEST_RECORD))
            .expect("the record is kept with the set-aside copies");
        assert_eq!(s3.object(&record).as_deref(), Some(&b"t"[..]));
        assert!(s3.object("rr/t/a/x.txt").is_none(), "not restored yet");

        s3.faults.failing_copies.lock().expect("faults").clear();
        for dir in ["rr/t/a/b", "rr/t/e"] {
            std::fs::remove_dir(s3.bucket_dir().join(dir))
                .expect("marker present after the failed restore");
            assert!(!s3.is_dir(dir), "{dir} marker removed");
        }
        let restored = storage.s3_recover_asides(db).await.expect("recover");
        assert_eq!(restored, 1);
        assert_eq!(s3.object("rr/t/a/x.txt").as_deref(), Some(&b"old x"[..]));
        for dir in ["rr/t/a/b", "rr/t/e"] {
            assert!(s3.is_dir(dir), "{dir} marker rewritten");
        }
        assert!(no_aside(&s3), "{:?}", s3.keys());
    });
}

/// `forget` reads an S3 storage's tree (its rows) through its transaction:
/// a path with a row exists, so nothing is dropped.
#[test]
fn forget_on_s3_keeps_paths_that_have_rows() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let storage = s3_storage(db, &s3, "fg").await;
        storage.put_bytes(db, "d/a.txt", b"a").await.expect("a");
        storage.forget(db, "d").await.expect("forget d");
        storage.forget(db, "").await.expect("forget root");
        assert!(row(db, &storage, "d").await.is_some());
        assert!(row(db, &storage, "d/a.txt").await.is_some());
        storage.forget(db, "nope").await.expect("forget missing");
    });
}
