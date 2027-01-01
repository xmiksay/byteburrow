//! inotify as a reconciler for external changes (issue #89): renames made
//! outside ByteBurrow are paired and move the rows with their ids (shares
//! survive, a directory's subtree included); a new file appears after the
//! write debounce with its hashing queued; an external delete drops the rows.
//! A `notify` directory behind a followed external symlink is never watched
//! (ADR 0023).

use crate::common;
use uuid::Uuid;

use std::sync::Arc;
use std::time::Duration;

use byteburrow::entity::{entry, shared, storage};
use byteburrow::inotify::InotifyHandler;
use byteburrow::storage::Storage;
use chrono::Utc;
use common::{make_storage, make_user, runtime, scratch_dir, test_db};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};

async fn row(db: &DatabaseConnection, storage_id: Uuid, path: &str) -> Option<entry::Model> {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
}

/// Aborts the spawned task when dropped.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Poll until `check` holds (the watcher works asynchronously).
async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[test]
fn external_changes_are_reconciled_and_renames_keep_ids() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "inotify", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());

        let file = storage.put_bytes(db, "w/a.txt", b"aaa").await.unwrap();
        let nested = storage.put_bytes(db, "w/sub/c.txt", b"ccc").await.unwrap();
        storage.set_notify(db, "w", true).await.unwrap();
        let share = shared::ActiveModel {
            path_id: Set(nested.id),
            owner_id: Set(owner.id),
            token: Set(None),
            can_write: Set(false),
            user_ids: Set(vec![]),
            group_ids: Set(vec![]),
            expires_at: Set(None),
            created_at: Set(Utc::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();

        // Another storage's `notify` directory: other suites share this DB, and
        // the watcher must leave their storages alone.
        let (other_stor, other_root) = make_storage(db, &owner).await;
        let other = Storage::new(other_stor.clone());
        other.put_bytes(db, "o/x.txt", b"x").await.unwrap();
        other.set_notify(db, "o", true).await.unwrap();

        let handler = InotifyHandler::new(db.clone(), Arc::new(tokio::sync::Notify::new()))
            .only_storage(stor.id);
        // Abort the watcher when the test ends (or panics): the runtime is
        // shared by the whole integration binary.
        let watcher = AbortOnDrop(tokio::spawn(handler.run()));
        // Let the handler register its watches.
        tokio::time::sleep(Duration::from_millis(1000)).await;

        // File rename.
        std::fs::rename(root.join("w/a.txt"), root.join("w/b.txt")).unwrap();
        eventually("file rename paired", || async {
            row(db, stor.id, "w/b.txt")
                .await
                .is_some_and(|r| r.id == file.id)
        })
        .await;
        assert!(row(db, stor.id, "w/a.txt").await.is_none());

        // Directory rename: the subtree moves, the share stays on the child.
        std::fs::rename(root.join("w/sub"), root.join("w/sub2")).unwrap();
        eventually("directory rename paired", || async {
            row(db, stor.id, "w/sub2/c.txt")
                .await
                .is_some_and(|r| r.id == nested.id)
        })
        .await;
        let kept = shared::Entity::find_by_id(share.id).one(db).await.unwrap();
        assert_eq!(kept.map(|s| s.path_id), Some(nested.id));

        // A new external file is tracked after the debounce — but not one in
        // the other storage, written first.
        std::fs::write(other_root.join("o/foreign.txt"), b"other").unwrap();
        std::fs::write(root.join("w/new.txt"), b"fresh").unwrap();
        eventually("new file tracked", || async {
            row(db, stor.id, "w/new.txt").await.is_some()
        })
        .await;
        assert!(
            row(db, other_stor.id, "o/foreign.txt").await.is_none(),
            "another storage is not watched"
        );

        // An external delete drops the row.
        std::fs::remove_file(root.join("w/b.txt")).unwrap();
        eventually("deleted file forgotten", || async {
            row(db, stor.id, "w/b.txt").await.is_none()
        })
        .await;

        drop(watcher);
        std::fs::remove_dir_all(root).ok();
        std::fs::remove_dir_all(other_root).ok();
    });
}

/// notify dereferences a watch root: a `notify` directory that is, or lies
/// behind, a followed external symlink is skipped, so its target is never
/// watched — a scan picks up changes there.
#[test]
fn a_notify_directory_outside_the_root_is_not_watched() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "inotify_ext", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let mut active: storage::ActiveModel = stor.into();
        active.follow_external_symlinks = Set(true);
        let stor = active.update(db).await.expect("follow");
        let storage = Storage::new(stor.clone());
        let outside = scratch_dir("byteburrow_inotify_target");
        std::fs::create_dir_all(outside.join("deep")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("ext")).unwrap();
        storage.mkdir(db, "in").await.unwrap();
        for dir in ["ext", "ext/deep", "in"] {
            storage.set_notify(db, dir, true).await.unwrap();
        }

        let handler = InotifyHandler::new(db.clone(), Arc::new(tokio::sync::Notify::new()))
            .only_storage(stor.id);
        let watcher = AbortOnDrop(tokio::spawn(handler.run()));
        tokio::time::sleep(Duration::from_millis(1000)).await;

        // Written first, behind the link; the watched `in/` proves the
        // watcher is running past its debounce.
        std::fs::write(outside.join("ext.txt"), b"x").unwrap();
        std::fs::write(outside.join("deep/deep.txt"), b"x").unwrap();
        std::fs::write(root.join("in/new.txt"), b"fresh").unwrap();
        eventually("inside file tracked", || async {
            row(db, stor.id, "in/new.txt").await.is_some()
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        for path in ["ext/ext.txt", "ext/deep/deep.txt"] {
            assert!(row(db, stor.id, path).await.is_none(), "{path} watched");
        }

        drop(watcher);
        std::fs::remove_dir_all(root).ok();
        std::fs::remove_dir_all(outside).ok();
    });
}
