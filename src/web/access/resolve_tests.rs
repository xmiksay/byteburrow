//! Unit tests of `resolve.rs`.

use super::*;
use crate::entity::entry::EntryType;
use crate::web::access::ShareRoot;
use std::path::{Path, PathBuf};

const SID: Uuid = Uuid::from_u128(7);

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "byteburrow_rootcache_{tag}_{}_{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

/// A cache already holding the local storage `SID` at `base`, so no query
/// runs (the disconnected `db` of the tests is never reached).
fn cache(base: &Path) -> RootCache {
    let mut cache = RootCache::default();
    cache.storages.insert(
        SID,
        Some(Storage::new(storage::Model {
            id: SID,
            path: base.to_string_lossy().into_owned(),
            ..Default::default()
        })),
    );
    cache
}

fn file(path: &str) -> entry::Model {
    let now = chrono::Utc::now();
    entry::Model {
        id: Uuid::now_v7(),
        storage_id: SID,
        user_id: SID,
        group_id: SID,
        parent_id: None,
        path: path.into(),
        hash: None,
        entry_type: EntryType::File,
        notify: false,
        size: 0,
        modified_at: now,
        created_at: now,
        content_type: None,
    }
}

#[tokio::test]
async fn a_failed_root_stays_a_500_for_fail_after_a_skip() {
    let base = scratch("fail");
    // A symlink to itself: resolving it is ELOOP, a real I/O error.
    std::os::unix::fs::symlink(base.join("loop"), base.join("loop")).expect("symlink");
    let mut cache = cache(&base);
    let db = DatabaseConnection::default();

    let skipped = cache
        .within(SID, "loop", "loop/a.jpg", OnIoError::Skip, &db)
        .await;
    assert!(matches!(skipped, Ok(false)), "{skipped:?}");
    let failed = cache
        .within(SID, "loop", "loop/a.jpg", OnIoError::Fail, &db)
        .await;
    assert!(
        matches!(failed, Err(ApiError::Internal { .. })),
        "{failed:?}"
    );

    // A missing root reaches nothing for either mode.
    for on_err in [OnIoError::Fail, OnIoError::Skip] {
        let gone = cache.within(SID, "gone", "gone/a.jpg", on_err, &db).await;
        assert!(matches!(gone, Ok(false)), "{gone:?}");
    }
    std::fs::remove_dir_all(&base).expect("cleanup");
}

#[tokio::test]
async fn reachable_preferring_write_picks_a_writable_entry_over_an_earlier_readable_one() {
    let base = scratch("prefer");
    std::fs::create_dir_all(base.join("ro")).expect("mkdir");
    std::fs::create_dir_all(base.join("rw")).expect("mkdir");
    let db = DatabaseConnection::default();
    let root = |path: &str, can_write| ShareRoot {
        storage_id: SID,
        path: path.into(),
        can_write,
    };
    let access = |roots| ContentAccess::Scoped {
        full: vec![],
        roots,
        resolved: cache(&base),
    };
    let (ro, rw, other) = (file("ro/a.jpg"), file("rw/bb.jpg"), file("x/c.jpg"));

    let mut both = access(vec![root("ro", false), root("rw", true)]);
    let found = both
        .reachable_preferring_write([&ro, &rw], OnIoError::Fail, &db)
        .await
        .expect("resolve");
    assert_eq!(
        found.map(|(e, w)| (e.path.as_str(), w)),
        Some(("rw/bb.jpg", true))
    );

    let mut read_only = access(vec![root("ro", false), root("rw", false)]);
    let found = read_only
        .reachable_preferring_write([&ro, &rw], OnIoError::Fail, &db)
        .await
        .expect("resolve");
    assert_eq!(
        found.map(|(e, w)| (e.path.as_str(), w)),
        Some(("ro/a.jpg", false))
    );

    let mut none = access(vec![root("ro", true)]);
    let found = none
        .reachable_preferring_write([&other], OnIoError::Fail, &db)
        .await
        .expect("resolve");
    assert!(found.is_none());

    let found = ContentAccess::All
        .reachable_preferring_write([&other], OnIoError::Fail, &db)
        .await
        .expect("admin");
    assert_eq!(
        found.map(|(e, w)| (e.path.as_str(), w)),
        Some(("x/c.jpg", true))
    );
    std::fs::remove_dir_all(&base).expect("cleanup");
}
