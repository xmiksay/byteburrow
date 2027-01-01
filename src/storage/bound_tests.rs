//! Unit tests of the share-root containment checks (`bound.rs`).

use super::*;
use crate::entity::storage;
use std::os::unix::fs::PermissionsExt;
use uuid::Uuid;

fn local(root: &Path) -> Storage {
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

fn scratch(tag: &str) -> PathBuf {
    crate::test_support::scratch_dir(&format!("byteburrow_bound_{tag}"))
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

/// Restores a directory's permissions when dropped, so a failing assertion
/// never leaves an unremovable directory behind.
struct Locked(PathBuf);

impl Drop for Locked {
    fn drop(&mut self) {
        std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755)).ok();
    }
}

/// Make `dir` unsearchable until the guard drops; `None` when the process
/// may still resolve below it (running as root), so an EACCES test has
/// nothing to show.
fn lock(dir: &Path, probe: &Path) -> Option<Locked> {
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let guard = Locked(dir.to_path_buf());
    std::fs::metadata(probe).is_err().then_some(guard)
}

#[tokio::test]
async fn an_unresolvable_share_root_is_unreachable_like_a_path_below_it() {
    let root = scratch("eacces");
    std::fs::create_dir_all(root.join("locked/share")).expect("mkdir");
    std::fs::create_dir_all(root.join("open/inner")).expect("mkdir");
    let s = local(&root);
    let Some(locked) = lock(&root.join("locked"), &root.join("locked/share")) else {
        std::fs::remove_dir_all(&root).ok();
        return;
    };
    // EACCES on the root: hidden, like EACCES below a root.
    assert!(
        s.share_bound("locked/share")
            .await
            .expect("eacces")
            .is_none()
    );
    assert!(
        !s.resolves_within("locked/share", "locked/share/x")
            .await
            .expect("eacces root")
    );
    let open = s
        .share_bound("")
        .await
        .expect("bound")
        .expect("storage root");
    assert!(
        !s.resolves_under(&open, "locked/share/x")
            .await
            .expect("eacces below")
    );
    assert!(s.resolves_under(&open, "open/inner").await.expect("open"));
    drop(locked);
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test]
async fn a_symlink_loop_is_an_error_not_a_denial() {
    let root = scratch("eloop");
    std::fs::create_dir_all(root.join("share")).expect("mkdir");
    std::os::unix::fs::symlink("loop", root.join("loop")).expect("symlink");
    std::os::unix::fs::symlink("self", root.join("share/self")).expect("symlink");
    let s = local(&root);
    s.share_bound("loop").await.expect_err("looping root");
    let bound = s
        .share_bound("share")
        .await
        .expect("bound")
        .expect("exists");
    s.resolves_under(&bound, "share/self")
        .await
        .expect_err("looping entry");
    std::fs::remove_dir_all(&root).ok();
}

/// A storage following external symlinks (ADR 0023) judges a share by the
/// storage path alone: what lies under the share root's path is inside,
/// wherever it resolves; anything else is outside, even when it resolves to
/// the same target. A missing root is still `NotFound`.
#[tokio::test]
async fn following_storages_bound_shares_by_storage_path() {
    let root = scratch("follow");
    let outside = scratch("follow_target");
    std::fs::create_dir_all(root.join("share")).expect("mkdir");
    std::fs::write(outside.join("f.txt"), "x").expect("write");
    std::os::unix::fs::symlink(&outside, root.join("share/ext")).expect("symlink");
    std::os::unix::fs::symlink(&outside, root.join("ext2")).expect("symlink");
    let mut model = local(&root).model;
    model.follow_external_symlinks = true;
    let s = Storage::new(model);

    for path in ["share/ext/f.txt", "share/ext/new/x.txt", "share"] {
        assert!(
            s.resolves_within("share", path).await.expect(path),
            "{path}"
        );
    }
    assert!(
        !s.resolves_within("share", "ext2/f.txt")
            .await
            .expect("other path")
    );
    assert!(
        !s.resolves_within("share", "shared/x")
            .await
            .expect("sibling")
    );
    // A share rooted behind the link: its bound is the link's storage path.
    let bound = s
        .share_bound("share/ext")
        .await
        .expect("bound")
        .expect("some");
    assert!(
        s.resolves_under(&bound, "share/ext/f.txt")
            .await
            .expect("under")
    );
    assert!(
        !s.resolves_under(&bound, "ext2/f.txt")
            .await
            .expect("same target")
    );
    let e = s
        .resolves_within("gone", "gone/x")
        .await
        .expect_err("no root");
    assert_eq!(e.kind(), io::ErrorKind::NotFound);

    // Off (the default), the same link leads nowhere.
    let off = local(&root);
    assert!(
        !off.resolves_within("share", "share/ext/f.txt")
            .await
            .expect("off")
    );
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&outside).ok();
}
