//! Unit tests of the scan's symlink descent (`scan.rs`).

use super::*;
use crate::entity::storage;
use uuid::Uuid;

fn following(root: &Path) -> Storage {
    Storage::new(storage::Model {
        id: Uuid::from_u128(1),
        path: root.to_string_lossy().into_owned(),
        follow_external_symlinks: true,
        ..Default::default()
    })
}

/// Only a symlinked directory outside the root is descended, every link to
/// it: a link back to a target on its own chain or above its own directory
/// (a cycle) is not, and the budget caps the descents.
#[tokio::test]
async fn descends_external_directory_targets_but_not_cycles() {
    let scratch = |t: &str| crate::test_support::scratch_dir(&format!("byteburrow_scan_{t}"));
    let root = scratch("root");
    let outside = scratch("target");
    let other = scratch("other");
    std::fs::create_dir_all(root.join("inner")).expect("mkdir");
    std::fs::create_dir_all(outside.join("sub")).expect("mkdir");
    std::fs::write(outside.join("f.txt"), "x").expect("write");
    let link = |to: &Path, at: PathBuf| std::os::unix::fs::symlink(to, at).expect("symlink");
    link(&outside, root.join("ext"));
    link(&outside, root.join("inner/again"));
    link(&outside, outside.join("loop"));
    link(&outside.join("sub"), outside.join("sub/me"));
    link(&other, outside.join("hop"));
    link(&outside, other.join("back"));
    link(&outside.join("f.txt"), root.join("file"));
    link(&root.join("inner"), root.join("internal"));
    link(&root.join("gone"), root.join("broken"));
    let s = following(&root);
    let base = s.canonical_root().await.expect("root");
    let target = std::fs::canonicalize(&outside).expect("canonical");
    let mut budget = 10;

    // Both links to the same target are descended.
    for path in ["ext", "inner/again"] {
        assert_eq!(
            s.follow_external(&base, path, &[], &mut budget).await,
            Some(target.clone()),
            "{path}"
        );
    }
    let chain = [target.clone()];
    // Cycles: to the chain's target, to the link's own directory, and over
    // a second external directory back to the first.
    assert_eq!(
        s.follow_external(&base, "ext/loop", &chain, &mut budget)
            .await,
        None
    );
    assert_eq!(
        s.follow_external(&base, "ext/sub/me", &chain, &mut budget)
            .await,
        None
    );
    let hop = s
        .follow_external(&base, "ext/hop", &chain, &mut budget)
        .await
        .expect("a second external target");
    let chain = [target.clone(), hop];
    assert_eq!(
        s.follow_external(&base, "ext/hop/back", &chain, &mut budget)
            .await,
        None
    );
    for path in ["file", "internal", "broken"] {
        assert_eq!(
            s.follow_external(&base, path, &[], &mut budget).await,
            None,
            "{path}"
        );
    }
    assert_eq!(budget, 7);
    let mut none_left = 0;
    assert_eq!(
        s.follow_external(&base, "ext", &[], &mut none_left).await,
        None
    );
    for dir in [&root, &outside, &other] {
        std::fs::remove_dir_all(dir).ok();
    }
}

/// Without the flag a path resolving outside the root is refused with the
/// marked error reconciliation drops rows on; a missing path is not one.
#[tokio::test]
async fn an_outside_path_is_marked_as_escaping_the_root() {
    let scratch = |t: &str| crate::test_support::scratch_dir(&format!("byteburrow_esc_{t}"));
    let root = scratch("root");
    let outside = scratch("target");
    std::os::unix::fs::symlink(&outside, root.join("ext")).expect("symlink");
    let mut s = following(&root);
    s.model.follow_external_symlinks = false;

    let e = s.resolve_safe_path("ext").await.expect_err("escapes");
    assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
    assert!(escapes_root(&e));
    let e = s.resolve_safe_path("gone").await.expect_err("missing");
    assert!(!escapes_root(&e));
    assert!(following(&root).resolve_safe_path("ext").await.is_ok());
    for dir in [&root, &outside] {
        std::fs::remove_dir_all(dir).ok();
    }
}

/// Switching the flag off drops the rows behind every outside link, reading
/// the paths a page at a time: a page of 2 splits the links' subtrees
/// across pages, and a link below a dropped one is never reported on its
/// own.
#[test]
fn forget_escaping_pages_through_the_paths() {
    crate::test_support::runtime().block_on(async {
        let db = crate::test_support::test_db().await;
        let mut s = crate::storage::tests::db_storage_with_tree().await;
        let root = PathBuf::from(&s.model.path);
        let outside = crate::test_support::scratch_dir("byteburrow_forget_target");
        for dir in ["a", "b", "c", "d"] {
            std::fs::create_dir_all(outside.join(dir)).expect("mkdir");
        }
        let link = |to: &Path, at: PathBuf| std::os::unix::fs::symlink(to, at).expect("symlink");
        link(&outside, root.join("ext1"));
        link(&outside, root.join("ext2"));
        link(&outside.join("a"), outside.join("z"));
        s.model.follow_external_symlinks = true;
        let mut paths = vec!["subdir".to_string()];
        for l in ["ext1", "ext2"] {
            paths.push(l.to_string());
            for child in ["a", "b", "c", "d", "z"] {
                paths.push(format!("{l}/{child}"));
            }
        }
        for p in &paths {
            s.ensure_entry(db, p).await.expect("index");
        }

        s.model.follow_external_symlinks = false;
        let dropped = s.forget_escaping_paged(db, 2).await.expect("forget");
        assert_eq!(dropped, ["ext1", "ext2"]);
        let left: Vec<String> = entry::Entity::find()
            .select_only()
            .column(entry::Column::Path)
            .filter(entry::Column::StorageId.eq(s.model.id))
            .filter(entry::Column::Path.ne(""))
            .into_tuple()
            .all(db)
            .await
            .expect("rows");
        assert_eq!(left, ["subdir"]);
        for dir in [&root, &outside] {
            std::fs::remove_dir_all(dir).ok();
        }
    });
}
