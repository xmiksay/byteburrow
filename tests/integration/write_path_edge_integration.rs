//! Edge cases of the single write path (issue #89, review round 3): a write
//! whose caller goes away still finishes (disk and rows never part), a
//! dangling symlink or a file gone outside ByteBurrow can be removed, and
//! renaming an untracked directory indexes its subtree and drops stale rows,
//! and a dangling symlink at a move/copy destination counts as existing.

use crate::common;
use uuid::Uuid;

use std::time::Duration;

use byteburrow::entity::entry;
use byteburrow::storage::Storage;
use common::{make_storage, make_user, runtime, test_db};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};

async fn row(db: &DatabaseConnection, storage_id: Uuid, path: &str) -> Option<entry::Model> {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
}

/// A rename whose future is dropped right after it started (a client
/// disconnect) still completes: the file moves and so does its row.
#[test]
fn dropped_write_future_still_completes() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "detach", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());
        let original = storage.put_bytes(db, "a.txt", b"payload").await.unwrap();

        // Polled once (that starts the detached write), then dropped.
        let started =
            tokio::time::timeout(Duration::ZERO, storage.rename(db, "a.txt", "b.txt", false)).await;
        assert!(
            started.is_err(),
            "the rename was still running when dropped"
        );

        let mut moved = None;
        for _ in 0..200 {
            moved = row(db, stor.id, "b.txt").await;
            if moved.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let moved = moved.expect("the row moved");
        assert_eq!(moved.id, original.id);
        assert!(root.join("b.txt").exists() && !root.join("a.txt").exists());
        assert!(row(db, stor.id, "a.txt").await.is_none());
        std::fs::remove_dir_all(root).ok();
    });
}

/// A dangling symlink is removed (the link, not its missing target); a row
/// whose file vanished outside ByteBurrow is forgotten instead of a 404;
/// only a path with neither a file nor a row is NotFound.
#[test]
fn remove_handles_dangling_symlinks_and_vanished_files() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "dangle", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());

        std::os::unix::fs::symlink(root.join("nowhere"), root.join("link")).unwrap();
        storage
            .remove(db, "link")
            .await
            .expect("remove dangling link");
        assert!(std::fs::symlink_metadata(root.join("link")).is_err());

        storage.put_bytes(db, "d/gone.txt", b"x").await.unwrap();
        std::fs::remove_dir_all(root.join("d")).unwrap();
        storage
            .remove(db, "d/gone.txt")
            .await
            .expect("forget vanished");
        assert!(row(db, stor.id, "d/gone.txt").await.is_none());

        match storage.remove(db, "never").await {
            Err(byteburrow::storage::WriteError::Io(e)) => {
                assert_eq!(e.kind(), std::io::ErrorKind::NotFound)
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
        std::fs::remove_dir_all(root).ok();
    });
}

/// Renaming a directory that has no row indexes the whole subtree at the
/// destination, and rows left under the source (tracked without their
/// parent) go instead of pointing at nothing.
#[test]
fn renaming_an_untracked_directory_indexes_its_subtree() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "untracked", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        std::fs::write(root.join("src/deep/f.txt"), b"f").unwrap();
        std::fs::write(root.join("src/g.txt"), b"g").unwrap();
        // A stale descendant row without the directory's own row.
        let now = chrono::Utc::now();
        entry::ActiveModel {
            storage_id: Set(stor.id),
            user_id: Set(owner.id),
            group_id: Set(stor.default_group),
            path: Set("src/g.txt".into()),
            entry_type: Set(entry::EntryType::File),
            notify: Set(false),
            size: Set(1),
            modified_at: Set(now),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        assert!(row(db, stor.id, "src").await.is_none(), "precondition");

        storage.rename(db, "src", "dst", false).await.unwrap();

        assert!(
            row(db, stor.id, "src/g.txt").await.is_none(),
            "stale row gone"
        );
        for path in ["dst", "dst/deep", "dst/deep/f.txt", "dst/g.txt"] {
            assert!(row(db, stor.id, path).await.is_some(), "{path} indexed");
        }
        let child = row(db, stor.id, "dst/deep/f.txt").await.unwrap();
        let parent = row(db, stor.id, "dst/deep").await.unwrap();
        assert_eq!(child.parent_id, Some(parent.id));
        std::fs::remove_dir_all(root).ok();
    });
}

/// A dangling symlink at the destination is an existing destination: rename
/// and copy without overwrite refuse it (409) and leave it; with overwrite
/// the link itself is replaced.
#[test]
fn dangling_symlink_destination_is_not_silently_replaced() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "dstlink", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());
        storage.put_bytes(db, "src.txt", b"src").await.unwrap();
        std::os::unix::fs::symlink(root.join("nowhere"), root.join("link")).unwrap();

        let refused = |r: Result<(), byteburrow::storage::WriteError>| match r {
            Err(byteburrow::storage::WriteError::Io(e)) => {
                assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists)
            }
            other => panic!("expected AlreadyExists, got {other:?}"),
        };
        refused(storage.rename(db, "src.txt", "link", false).await);
        refused(storage.copy(db, "src.txt", "link", false).await);
        assert!(
            std::fs::symlink_metadata(root.join("link"))
                .unwrap()
                .is_symlink()
        );
        assert!(root.join("src.txt").exists());

        storage.rename(db, "src.txt", "link", true).await.unwrap();
        let replaced = std::fs::symlink_metadata(root.join("link")).unwrap();
        assert!(replaced.is_file(), "the link was replaced by the file");
        assert!(!root.join("nowhere").exists(), "the target was not created");
        std::fs::remove_dir_all(root).ok();
    });
}
