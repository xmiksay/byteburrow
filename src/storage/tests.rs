use super::*;
use std::sync::atomic::{AtomicU32, Ordering};
use uuid::Uuid;

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Build a `Storage` rooted at a fresh temp directory holding one file.
async fn temp_storage() -> Storage {
    let root = crate::test_support::scratch_dir("byteburrow_storage_test");
    fs::write(root.join("inside.txt"), b"inside").await.unwrap();

    Storage::new(storage::Model {
        id: Uuid::from_u128(1),
        name: "test".to_string(),
        description: None,
        path: root.to_string_lossy().into_owned(),
        default_user: Uuid::from_u128(1),
        default_group: Uuid::from_u128(1),
        ignore_patterns: String::new(),
        ..Default::default()
    })
}

/// Remove a test storage's scratch root.
fn cleanup(storage: &Storage) {
    std::fs::remove_dir_all(&storage.model.path).expect("cleanup");
}

#[tokio::test]
async fn resolve_safe_path_allows_files_inside_root() {
    let storage = temp_storage().await;
    let resolved = storage.resolve_safe_path("inside.txt").await.unwrap();
    assert!(resolved.ends_with("inside.txt"));
    cleanup(&storage);
}

#[tokio::test]
async fn resolve_entry_returns_canonical_path_and_kind() {
    let storage = temp_storage().await;
    let (path, stat) = storage.resolve_entry("inside.txt").await.unwrap();
    assert_eq!(path, storage.resolve_safe_path("inside.txt").await.unwrap());
    assert_eq!((stat.entry_type, stat.size), (EntryType::File, 6));
    let (_, root) = storage.resolve_entry("").await.unwrap();
    assert!(root.is_dir());
    cleanup(&storage);
}

#[tokio::test]
async fn resolve_safe_path_rejects_parent_traversal() {
    let storage = temp_storage().await;
    // A real target outside the root (/etc/passwd exists) must still be
    // rejected because it escapes the canonicalized storage root. Enough
    // `..` to reach `/` from the scratch root, however deep `target/` is.
    let escape = format!("{}etc/passwd", "../".repeat(64));
    let err = storage
        .resolve_safe_path(&escape)
        .await
        .expect_err("traversal must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    cleanup(&storage);
}

#[tokio::test]
async fn upload_temp_paths_are_never_read() {
    let storage = temp_storage().await;
    let dir = format!("{TMP_PREFIX}nc-someone-abc");
    fs::create_dir_all(storage.get_full_path(&dir))
        .await
        .unwrap();
    fs::write(storage.get_full_path(&format!("{dir}/000001")), b"chunk")
        .await
        .unwrap();
    for path in [dir.clone(), format!("{dir}/000001")] {
        let err = storage.stat(&path).await.expect_err("temp path");
        assert_eq!(err.kind(), io::ErrorKind::NotFound, "{path}");
        let err = storage.read_range(&path, 0..1).await.err().expect("temp");
        assert_eq!(err.kind(), io::ErrorKind::NotFound, "{path}");
        assert!(!storage.entry_exists(&path).await, "{path}");
    }
    let err = storage.list_directory_fs(&dir).await.expect_err("temp dir");
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    // The scan still reaches it lexically, to sweep it once stale.
    assert!(storage.resolve_safe_path_lexical(&dir).await.is_ok());
    cleanup(&storage);
}

#[tokio::test]
async fn resolve_safe_path_lexical_rejects_parent_traversal() {
    let storage = temp_storage().await;
    let err = storage
        .resolve_safe_path_lexical("../escape.txt")
        .await
        .expect_err("traversal must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    cleanup(&storage);
}

#[tokio::test]
async fn resolve_safe_path_lexical_treats_leading_slash_as_relative() {
    let storage = temp_storage().await;
    // A leading `/` is stripped before joining, so this must resolve
    // *inside* the storage root rather than escaping to the real /etc.
    let resolved = storage
        .resolve_safe_path_lexical("/etc/passwd")
        .await
        .expect("leading slash must not error");
    let root = tokio::fs::canonicalize(&storage.model.path).await.unwrap();
    assert!(resolved.starts_with(&root));
    cleanup(&storage);
}

// ── list_directory_fs (filesystem only, no DB) ────────────────

/// Build a storage rooted at a fresh temp dir with one file + one subdir.
/// Uses a caller-supplied `storage_id` so each DB-backed test isolates its
/// rows from the others (all share one migrated test database).
async fn temp_storage_with_tree() -> Storage {
    temp_storage_with_tree_id(Uuid::from_u128(9001)).await
}

async fn temp_storage_with_tree_id(storage_id: Uuid) -> Storage {
    let root = crate::test_support::scratch_dir("byteburrow_storage_tree");
    fs::write(root.join("file_a.txt"), b"hello").await.unwrap();
    fs::write(root.join("file_b.bin"), [0u8; 100])
        .await
        .unwrap();
    fs::create_dir_all(root.join("subdir")).await.unwrap();

    Storage::new(storage::Model {
        id: storage_id,
        name: "test".to_string(),
        description: None,
        path: root.to_string_lossy().into_owned(),
        default_user: Uuid::from_u128(1),
        default_group: Uuid::from_u128(1),
        ignore_patterns: String::new(),
        ..Default::default()
    })
}

#[tokio::test]
async fn list_directory_fs_reports_relative_paths_types_and_sizes() {
    let storage = temp_storage_with_tree().await;

    let entries = storage.list_directory_fs("").await.expect("list fs root");
    let by_path: std::collections::HashMap<String, DirectoryEntry> =
        entries.into_iter().map(|e| (e.path.clone(), e)).collect();

    let a = by_path.get("file_a.txt").expect("file_a.txt present");
    assert_eq!(a.entry_type, EntryType::File);
    assert_eq!(a.size, 5);
    assert!(a.id.is_none(), "FS-only entries carry no DB id");

    let b = by_path.get("file_b.bin").expect("file_b.bin present");
    assert_eq!(b.entry_type, EntryType::File);
    assert_eq!(b.size, 100);

    let dir = by_path.get("subdir").expect("subdir present");
    assert_eq!(dir.entry_type, EntryType::Directory);
    cleanup(&storage);
}

// ── DB-backed entry tests ──────────────────────────────────────
//
// These use the shared runtime + migrated DB (see `crate::test_support`).
// They run under `#[test]` + `block_on`, NOT `#[tokio::test]`, because the
// process-global runtime must outlive the test (a per-test runtime would
// drop mid-test and hang the connection pool's background tasks).
//
// `entry` has FKs to `storage`/`user`/`group`, so each test inserts real
// rows (auto-increment ids) rather than a fake hardcoded storage id.

use crate::entity::{group, user};
use crate::test_support;
use sea_orm::{ActiveModelTrait, Set};

/// Insert a user, group, and storage row, returning a `Storage` whose
/// `model.id` exists in the DB (satisfying the `entry.storage_id` FK).
pub(super) async fn db_storage_with_tree() -> Storage {
    let db = test_support::test_db().await;
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let uname = format!("dbtree_user_{n}");

    let u = user::ActiveModel {
        name: Set(uname.clone()),
        description: Set(None),
        username: Set(uname),
        // Placeholder password — these storage tests never authenticate.
        password: Set(format!("dbtree_pw_{n}")),
        enabled: Set(true),
        admin: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert user");

    let g = group::ActiveModel {
        name: Set(format!("dbtree_group_{n}")),
        description: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert group");

    let root = crate::test_support::scratch_dir("byteburrow_dbtree");
    fs::write(root.join("file_a.txt"), b"hello").await.unwrap();
    fs::write(root.join("file_b.bin"), [0u8; 100])
        .await
        .unwrap();
    fs::create_dir_all(root.join("subdir")).await.unwrap();

    let s = storage::ActiveModel {
        name: Set(format!("dbtree_storage_{n}")),
        description: Set(None),
        path: Set(root.to_string_lossy().into_owned()),
        default_user: Set(u.id),
        default_group: Set(g.id),
        ignore_patterns: Set(String::new()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert storage");

    Storage::new(s)
}

#[test]
fn ensure_entry_creates_then_returns_existing_and_sets_parent() {
    test_support::runtime().block_on(async {
        let storage = db_storage_with_tree().await;
        let db = test_support::test_db().await;
        fs::create_dir_all(storage.model.path.clone() + "/nested")
            .await
            .unwrap();
        fs::write(storage.model.path.clone() + "/nested/leaf.txt", b"leaf")
            .await
            .unwrap();

        let first = storage
            .ensure_entry(db, "nested/leaf.txt")
            .await
            .expect("ensure_entry first");
        assert_eq!(first.path, "nested/leaf.txt");
        assert_eq!(first.entry_type, EntryType::File);
        assert!(
            first.parent_id.is_some(),
            "nested entry must carry a parent_id"
        );

        let second = storage
            .ensure_entry(db, "nested/leaf.txt")
            .await
            .expect("ensure_entry second");
        assert_eq!(
            first.id, second.id,
            "second call returns the existing entry, not a duplicate"
        );
        cleanup(&storage);
    });
}

#[test]
fn list_directory_merges_fs_and_db() {
    test_support::runtime().block_on(async {
        let storage = db_storage_with_tree().await;
        let db = test_support::test_db().await;

        // Ensure the on-disk file so it lands in the DB.
        storage
            .ensure_entry(db, "file_a.txt")
            .await
            .expect("ensure file_a");

        let entries = storage
            .list_directory(db, "", &super::PathAccess::Storage)
            .await
            .expect("list_directory");

        let find = |name: &str| {
            entries
                .iter()
                .find(|e| e.path == name)
                .unwrap_or_else(|| panic!("missing {name}"))
        };

        // file_a.txt is in both FS and DB → carries a DB id.
        let a = find("file_a.txt");
        assert!(a.id.is_some(), "merged entry carries DB id");

        // file_b.bin is FS-only → id None.
        let b = find("file_b.bin");
        assert!(b.id.is_none(), "FS-only entry has id None");
        cleanup(&storage);
    });
}

// ── format_size ───────────────────────────────────────────────

#[test]
fn format_size_bytes_unchanged() {
    assert_eq!(format_size(0), "0 B");
    assert_eq!(format_size(1), "1 B");
    assert_eq!(format_size(500), "500 B");
    assert_eq!(format_size(1023), "1023 B");
}

#[test]
fn format_size_kilobyte_boundary() {
    // Exactly 1024 B == 1.0 KB.
    assert_eq!(format_size(1024), "1.0 KB");
    assert_eq!(format_size(1536), "1.5 KB");
}

#[test]
fn format_size_megabyte_boundary() {
    // 1024^2 == 1.0 MB.
    assert_eq!(format_size(1024 * 1024), "1.0 MB");
    // 2.5 MB
    let two_half = (2.5 * 1024.0 * 1024.0) as i64;
    assert_eq!(format_size(two_half), "2.5 MB");
}

#[test]
fn format_size_gigabyte_and_up() {
    assert_eq!(format_size(1024 * 1024 * 1024), "1.0 GB");
    // 5 GB stays in GB (TB is the next unit but below TB threshold).
    assert_eq!(format_size(5 * 1024 * 1024 * 1024), "5.0 GB");
    // The terabyte boundary is the last unit: a huge size is capped at TB.
    assert_eq!(format_size(1024_i64.pow(4)), "1.0 TB");
}

/// A path to create is judged by its deepest existing ancestor: below a
/// symlink leading out of the root it is refused before anything exists,
/// unless the storage follows external symlinks (ADR 0023).
#[tokio::test]
async fn check_creatable_judges_the_deepest_existing_ancestor() {
    let mut storage = temp_storage().await;
    let root = PathBuf::from(&storage.model.path);
    let outside = crate::test_support::scratch_dir("byteburrow_storage_creatable");
    std::os::unix::fs::symlink(&outside, root.join("ext")).unwrap();

    storage.check_creatable("new/deep/x").await.expect("inside");
    storage
        .check_creatable("inside.txt")
        .await
        .expect("existing");
    for path in ["ext", "ext/a/b", "ext/x.txt"] {
        let e = storage.check_creatable(path).await.expect_err(path);
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{path}");
    }
    storage.model.follow_external_symlinks = true;
    storage.check_creatable("ext/a/b").await.expect("followed");
    std::fs::remove_dir_all(&outside).ok();
    cleanup(&storage);
}

/// A path — or, not created yet, its deepest existing ancestor — is outside
/// the root when it is or lies behind a symlink leading out, with or
/// without the flag; inside paths, existing or not, are not.
#[tokio::test]
async fn resolves_outside_root_judges_the_deepest_existing_ancestor() {
    let mut storage = temp_storage().await;
    let root = PathBuf::from(&storage.model.path);
    let outside = crate::test_support::scratch_dir("byteburrow_storage_outside");
    std::os::unix::fs::symlink(&outside, root.join("ext")).unwrap();
    for follow in [false, true] {
        storage.model.follow_external_symlinks = follow;
        for path in ["", "inside.txt", "new/deep"] {
            assert!(!storage.resolves_outside_root(path).await.expect(path));
        }
        for path in ["ext", "ext/new/deep"] {
            assert!(storage.resolves_outside_root(path).await.expect(path));
        }
    }
    std::fs::remove_dir_all(&outside).ok();
    cleanup(&storage);
}
