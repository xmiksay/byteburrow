//! `DELE`/`RNTO` of a session's own upload against a concurrent replace
//! (#129, ADR 0018 amendment): the check of the session's (row id, hash)
//! and the remove or rename run under one row lock
//! (`Storage::remove_expected`/`rename_expected`). The test holds the
//! upload's row lock, lets the FTP command run into it (proven with
//! `pg_blocking_pids`, no sleeps), replaces the file and commits: the
//! command must then refuse, leaving the new content where it is. A real
//! replace (`Storage::put_bytes`) queued with the command on the same row
//! lock — before it and after it — serializes with it in queue order: the
//! one queued second sees the first's result. Checked without FTP on an
//! S3 storage as well.

use crate::common::ftp::{code, login, make_drop, put, start};
use crate::common::locks::{backend_pid, own_pool, wait_blocked_by, wait_blocked_by_any};
use crate::common::s3::FakeS3;
use crate::common::{make_storage, make_user, runtime};
use byteburrow::entity::entry;
use byteburrow::storage::{Expected, Storage, WriteError};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, EntityTrait,
    QueryFilter, Statement, TransactionTrait,
};
use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;
use tokio::sync::oneshot;
use uuid::Uuid;

async fn row(db: &DatabaseConnection, storage: Uuid, path: &str) -> Option<entry::Model> {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
}

/// Begin a transaction holding the row at `path` `FOR UPDATE`.
async fn hold_row(db: &DatabaseConnection, storage: Uuid, path: &str) -> DatabaseTransaction {
    let hold = db.begin().await.expect("begin");
    hold.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT 1 FROM entry WHERE storage_id = $1 AND path = $2 FOR UPDATE",
        [storage.into(), path.into()],
    ))
    .await
    .expect("lock the row");
    hold
}

/// Once a session waits on `hold`, replace the file at `path` with `bytes`
/// — on disk and in its row, as a replace through the write path does under
/// the same lock — and commit.
async fn replace_when_blocked(
    db: &DatabaseConnection,
    hold: DatabaseTransaction,
    (storage, root): (Uuid, &Path),
    path: &str,
    bytes: &[u8],
) {
    wait_blocked_by(db, backend_pid(&hold).await).await;
    std::fs::write(root.join(path), bytes).expect("replace on disk");
    hold.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE entry SET hash = $1, size = $2 WHERE storage_id = $3 AND path = $4",
        [
            Sha256::digest(bytes).to_vec().into(),
            i64::try_from(bytes.len()).expect("size").into(),
            storage.into(),
            path.into(),
        ],
    ))
    .await
    .expect("replace the row");
    hold.commit().await.expect("commit the replace");
}

#[test]
fn a_replace_while_dele_or_rnto_waits_is_never_removed_or_moved() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let owner = make_user(db, "ftp_toctou", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::create_dir_all(root.join("in")).expect("mkdir");
        let (user, pass) = make_drop(db, &owner, &stor, "in").await;
        let mut ftp = login(start(db).await, &user, &pass).await.expect("login");
        put(&mut ftp, "a.pdf", b"mine a").await.expect("STOR a");
        put(&mut ftp, "b.pdf", b"mine b").await.expect("STOR b");
        let ids = (
            row(db, stor.id, "in/a.pdf").await.expect("a").id,
            row(db, stor.id, "in/b.pdf").await.expect("b").id,
        );

        let hold = hold_row(db, stor.id, "in/a.pdf").await;
        let (dele, ()) = tokio::join!(
            ftp.rm("a.pdf"),
            replace_when_blocked(db, hold, (stor.id, &root), "in/a.pdf", b"owner's new a")
        );
        assert_eq!(code(dele), 550, "DELE of a replaced upload");
        assert_eq!(
            std::fs::read(root.join("in/a.pdf")).expect("kept"),
            b"owner's new a"
        );
        assert_eq!(
            row(db, stor.id, "in/a.pdf").await.map(|r| r.id),
            Some(ids.0)
        );

        // `RNFR` passes its check before the replace; `RNTO` waits.
        let hold = hold_row(db, stor.id, "in/b.pdf").await;
        let (rename, ()) = tokio::join!(
            ftp.rename("b.pdf", "c.pdf"),
            replace_when_blocked(db, hold, (stor.id, &root), "in/b.pdf", b"owner's new b")
        );
        assert_eq!(code(rename), 550, "RNTO of a replaced upload");
        assert_eq!(
            std::fs::read(root.join("in/b.pdf")).expect("kept"),
            b"owner's new b"
        );
        assert!(!root.join("in/c.pdf").exists());
        assert_eq!(
            row(db, stor.id, "in/b.pdf").await.map(|r| r.id),
            Some(ids.1)
        );
        assert!(row(db, stor.id, "in/c.pdf").await.is_none());

        // An unchanged upload still goes.
        put(&mut ftp, "d.pdf", b"mine d").await.expect("STOR d");
        ftp.rm("d.pdf").await.expect("DELE of an unchanged upload");
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn a_real_replace_and_dele_or_rnto_take_turns_on_the_row_lock() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let owner = make_user(db, "ftp_toctou_put", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::create_dir_all(root.join("in")).expect("mkdir");
        let storage = Storage::open(stor.clone(), db);
        let (user, pass) = make_drop(db, &owner, &stor, "in").await;
        let mut ftp = login(start(db).await, &user, &pass).await.expect("login");

        // The replace queues on the row first, `DELE` behind it.
        put(&mut ftp, "a.pdf", b"mine a").await.expect("STOR a");
        let mine = row(db, stor.id, "in/a.pdf").await.expect("a").id;
        let hold = hold_row(db, stor.id, "in/a.pdf").await;
        let gate = backend_pid(&hold).await;
        let (queued, put_waits) = oneshot::channel();
        let (replaced, dele, ()) = tokio::join!(
            storage.put_bytes(db, "in/a.pdf", b"owner's new a"),
            async {
                put_waits.await.expect("the replace waits");
                ftp.rm("a.pdf").await
            },
            async {
                let putter = wait_blocked_by(db, gate).await;
                queued.send(()).expect("signal");
                wait_blocked_by_any(db, &[gate, putter], putter).await;
                hold.commit().await.expect("open the gate");
            }
        );
        let replaced = replaced.expect("the replace");
        assert_eq!(
            std::fs::read(root.join("in/a.pdf")).expect("the replace is kept"),
            b"owner's new a"
        );
        assert_eq!(
            row(db, stor.id, "in/a.pdf").await.map(|r| r.id),
            Some(replaced.id)
        );
        // Postgres grants the row lock's waiters in queue order: the replace
        // runs first, and `DELE` then finds a changed row.
        assert_eq!(code(dele), 550, "DELE after the replace");
        assert_eq!(replaced.id, mine, "the replace kept the row");

        // `RNTO` queues first, the replace behind it.
        put(&mut ftp, "b.pdf", b"mine b").await.expect("STOR b");
        let mine = row(db, stor.id, "in/b.pdf").await.expect("b").id;
        let hold = hold_row(db, stor.id, "in/b.pdf").await;
        let gate = backend_pid(&hold).await;
        let (queued, rnto_waits) = oneshot::channel();
        let (rename, replaced, ()) = tokio::join!(
            ftp.rename("b.pdf", "c.pdf"),
            async {
                rnto_waits.await.expect("RNTO waits");
                storage.put_bytes(db, "in/b.pdf", b"owner's new b").await
            },
            async {
                let renamer = wait_blocked_by(db, gate).await;
                queued.send(()).expect("signal");
                wait_blocked_by_any(db, &[gate, renamer], renamer).await;
                hold.commit().await.expect("open the gate");
            }
        );
        let replaced = replaced.expect("the replace");
        assert_eq!(
            std::fs::read(root.join("in/b.pdf")).expect("the replace is kept"),
            b"owner's new b"
        );
        // `RNTO` runs first: the upload moved, the replace wrote a new row.
        rename.expect("RNTO ahead of the replace");
        assert_eq!(
            std::fs::read(root.join("in/c.pdf")).expect("moved"),
            b"mine b"
        );
        assert_eq!(row(db, stor.id, "in/c.pdf").await.map(|r| r.id), Some(mine));
        assert_ne!(replaced.id, mine, "the replace wrote a new row");
        assert_eq!(
            row(db, stor.id, "in/b.pdf").await.map(|r| r.id),
            Some(replaced.id)
        );
        let _ = std::fs::remove_dir_all(root);
    });
}

fn refused(result: Result<(), WriteError>) -> bool {
    matches!(result, Err(WriteError::Io(e)) if e.kind() == io::ErrorKind::PermissionDenied)
}

#[test]
fn conditional_writes_on_s3_act_only_on_the_expected_row() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let s3 = FakeS3::start().await;
        let owner = make_user(db, "s3_expected", "pw").await;
        let storage = Storage::open(s3.make_storage(db, &owner, "exp").await, db);
        let first = storage.put_bytes(db, "a.pdf", b"one").await.expect("put");
        let stale = Expected::of(&first);
        let now = storage
            .put_bytes(db, "a.pdf", b"two")
            .await
            .expect("replace");

        assert!(refused(
            storage.remove_expected(db, "a.pdf", stale.clone()).await
        ));
        assert!(refused(
            storage.rename_expected(db, "a.pdf", "b.pdf", stale).await
        ));
        assert!(row(db, storage.model.id, "a.pdf").await.is_some());
        assert!(row(db, storage.model.id, "b.pdf").await.is_none());

        let current = Expected::of(&now);
        storage
            .rename_expected(db, "a.pdf", "b.pdf", current.clone())
            .await
            .expect("rename the expected row");
        storage
            .remove_expected(db, "b.pdf", current)
            .await
            .expect("remove the expected row");
        assert!(row(db, storage.model.id, "b.pdf").await.is_none());
    });
}

/// A conditional rename whose source is gone — removed through the write
/// path or outside ByteBurrow — is refused like a replaced one
/// (`PermissionDenied`, not `NotFound`), so FTP forgets the stale upload.
#[test]
fn a_conditional_rename_of_a_gone_source_is_refused_as_changed() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let owner = make_user(db, "gone_expected", "pw").await;
        let (model, root) = make_storage(db, &owner).await;
        let local = Storage::open(model, db);
        let s3 = FakeS3::start().await;
        let bucket = Storage::open(s3.make_storage(db, &owner, "gone").await, db);
        for storage in [&local, &bucket] {
            let up = storage.put_bytes(db, "a.pdf", b"one").await.expect("put");
            storage.remove(db, "a.pdf").await.expect("remove");
            let renamed = storage
                .rename_expected(db, "a.pdf", "b.pdf", Expected::of(&up))
                .await;
            let shown = format!("{renamed:?}");
            assert!(refused(renamed), "removed: {shown}");
        }
        let up = local.put_bytes(db, "c.pdf", b"one").await.expect("put");
        std::fs::remove_file(root.join("c.pdf")).expect("remove outside");
        let renamed = local
            .rename_expected(db, "c.pdf", "d.pdf", Expected::of(&up))
            .await;
        let shown = format!("{renamed:?}");
        assert!(refused(renamed), "removed outside: {shown}");
        assert!(row(db, local.model.id, "d.pdf").await.is_none());
        let _ = std::fs::remove_dir_all(root);
    });
}
