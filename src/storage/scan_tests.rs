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

/// Only a symlinked directory outside the root is descended, each target
/// once: a link back to a target already walked (a cycle) is not.
#[tokio::test]
async fn descends_each_external_directory_target_once() {
    let scratch = |t: &str| crate::test_support::scratch_dir(&format!("byteburrow_scan_{t}"));
    let root = scratch("root");
    let outside = scratch("target");
    std::fs::create_dir_all(root.join("inner")).expect("mkdir");
    std::fs::write(outside.join("f.txt"), "x").expect("write");
    std::os::unix::fs::symlink(&outside, root.join("ext")).expect("symlink");
    std::os::unix::fs::symlink(&outside, outside.join("loop")).expect("symlink");
    std::os::unix::fs::symlink(outside.join("f.txt"), root.join("file")).expect("symlink");
    std::os::unix::fs::symlink(root.join("inner"), root.join("internal")).expect("symlink");
    std::os::unix::fs::symlink(root.join("gone"), root.join("broken")).expect("symlink");
    let s = following(&root);
    let base = s.canonical_root().await.expect("root");
    let mut followed = HashSet::new();

    assert!(s.follow_external(&base, "ext", &mut followed).await);
    assert!(!s.follow_external(&base, "ext/loop", &mut followed).await);
    for path in ["file", "internal", "broken"] {
        assert!(
            !s.follow_external(&base, path, &mut followed).await,
            "{path}"
        );
    }
    assert_eq!(followed.len(), 1);
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&outside).ok();
}
