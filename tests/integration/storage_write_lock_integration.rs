//! Every write of the `Storage` write path takes the storage-row lock
//! (`Storage::begin_write`, #133, ADR 0021 amendment 2026-12-31), on both
//! backends. With the row held `FOR UPDATE` — what a location change holds
//! — each write waits (proven with `pg_blocking_pids`), and once the
//! location changed under it, it is refused with `ResourceBusy`. A write
//! path that began its transaction without the lock would not be refused
//! (and, unless an insert's foreign key happened to wait, not wait).

use crate::common::locks::{backend_pid, own_pool, wait_blocked_by};
use crate::common::s3::FakeS3;
use crate::common::{make_storage, make_user, runtime};
use byteburrow::storage::{Storage, WriteError};
use futures_util::future::BoxFuture;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait};
use std::io;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug)]
enum Op {
    Put,
    PutNew,
    Mkdir,
    Rename,
    Copy,
    Remove,
    ReconcilePath,
    Forget,
    ReconcileRename,
    Rehash,
}

const BOTH: [Op; 6] = [
    Op::Put,
    Op::PutNew,
    Op::Mkdir,
    Op::Rename,
    Op::Copy,
    Op::Remove,
];
const LOCAL_ONLY: [Op; 4] = [
    Op::ReconcilePath,
    Op::Forget,
    Op::ReconcileRename,
    Op::Rehash,
];

/// Prepare what `op` needs (before the lock is held), then return `op`.
async fn prepare(
    op: Op,
    storage: &Storage,
    db: &DatabaseConnection,
    root: Option<&PathBuf>,
) -> BoxFuture<'static, anyhow::Result<()>> {
    let disk = |p: &str| root.expect("a local storage").join(p);
    let mut row_id = None;
    match op {
        Op::Rename | Op::Copy | Op::Remove | Op::Forget | Op::ReconcileRename | Op::Rehash => {
            row_id = Some(storage.put_bytes(db, "a.txt", b"a").await.expect("a").id);
        }
        _ => {}
    }
    match op {
        Op::ReconcilePath => std::fs::write(disk("ext.txt"), b"ext").expect("ext"),
        Op::Forget => std::fs::remove_file(disk("a.txt")).expect("gone"),
        Op::ReconcileRename => std::fs::rename(disk("a.txt"), disk("r.txt")).expect("mv"),
        _ => {}
    }
    let (s, db) = (storage.clone(), db.clone());
    Box::pin(async move {
        let done: Result<(), WriteError> = match op {
            Op::Put => s.put_bytes(&db, "p.txt", b"p").await.map(drop),
            Op::PutNew => {
                let body = futures_util::stream::iter([Ok::<_, io::Error>(&b"n"[..])]);
                s.put_new(&db, "n.txt", body, u64::MAX).await.map(drop)
            }
            Op::Mkdir => s.mkdir(&db, "d").await.map(drop),
            Op::Rename => s.rename(&db, "a.txt", "b.txt", false).await,
            Op::Copy => s.copy(&db, "a.txt", "c.txt", false).await,
            Op::Remove => s.remove(&db, "a.txt").await,
            Op::ReconcilePath => s.reconcile_path(&db, "ext.txt").await.map(drop),
            Op::Forget => s.forget(&db, "a.txt").await,
            Op::ReconcileRename => s.reconcile_rename(&db, "a.txt", "r.txt").await,
            Op::Rehash => return Storage::rehash_entry(&db, row_id.expect("row")).await,
        };
        Ok(done?)
    })
}

/// Run `op` while the storage row is held `FOR UPDATE`: it must wait, and
/// be refused once `relocate` moved the storage.
async fn assert_locked(
    db: &DatabaseConnection,
    storage: &Storage,
    root: Option<&PathBuf>,
    op: Op,
    relocate: &str,
) {
    let run = prepare(op, storage, db, root).await;
    let hold = db.begin().await.expect("begin");
    hold.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT 1 FROM storage WHERE id = $1 FOR UPDATE",
        [storage.model.id.into()],
    ))
    .await
    .expect("lock the storage row");
    let task = tokio::spawn(run);
    wait_blocked_by(db, backend_pid(&hold).await).await;
    hold.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        relocate,
        [storage.model.id.into()],
    ))
    .await
    .expect("relocate");
    hold.commit().await.expect("commit the move");
    let err = task
        .await
        .expect("join")
        .expect_err(&format!("{op:?} must be refused"));
    let moved = match err.downcast_ref::<WriteError>() {
        Some(WriteError::Io(e)) => byteburrow::storage::is_storage_moved(e),
        _ => panic!("{op:?}: {err:#}"),
    };
    assert!(moved, "{op:?}: {err:#}");
}

#[test]
fn every_local_write_waits_for_a_location_change_and_is_refused() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let owner = make_user(db, "wlock", "pw").await;
        for op in BOTH.into_iter().chain(LOCAL_ONLY) {
            let (model, root) = make_storage(db, &owner).await;
            let storage = Storage::new(model);
            let relocate = "UPDATE storage SET path = path || '-moved' WHERE id = $1";
            assert_locked(db, &storage, Some(&root), op, relocate).await;
            let _ = std::fs::remove_dir_all(&root);
        }
    });
}

#[test]
fn every_s3_write_waits_for_a_location_change_and_is_refused() {
    runtime().block_on(async {
        let db = &own_pool().await;
        let s3 = FakeS3::start().await;
        let owner = make_user(db, "wlock3", "pw").await;
        for (i, op) in BOTH.into_iter().enumerate() {
            let model = s3.make_storage(db, &owner, &format!("wl{i}")).await;
            let storage = Storage::open(model, db);
            let relocate = "UPDATE storage SET s3_prefix = s3_prefix || '-moved' WHERE id = $1";
            assert_locked(db, &storage, None, op, relocate).await;
        }
    });
}
