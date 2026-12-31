//! Scratch directories for tests, next to the test binary under `target/` —
//! never `std::env::temp_dir()` (`/tmp` is RAM on the dev machine, #151).
//!
//! Shared by the lib unit tests (`test_support::scratch_dir`) and the
//! integration harness (`common::scratch_dir`, included by `#[path]`).
//! `make lint` (`scripts/check-no-tmp.sh`) refuses `temp_dir()` elsewhere.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// This process's scratch root: `<test binary dir>/test-scratch/<pid>`.
/// The first call removes the roots of processes that are gone, so what a
/// test left behind (a panic before its cleanup) lasts one run at most.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let parent = std::env::current_exe()
            .expect("test binary path")
            .with_file_name("test-scratch");
        if let Ok(entries) = std::fs::read_dir(&parent) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let alive = name
                    .to_str()
                    .and_then(|n| n.parse::<u32>().ok())
                    .is_some_and(|pid| Path::new("/proc").join(pid.to_string()).exists());
                if !alive {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        parent.join(std::process::id().to_string())
    })
}

/// A fresh, created, empty directory `<root>/<prefix>_<uuid>`; the test
/// removes it when done.
pub fn scratch_dir(prefix: &str) -> PathBuf {
    let dir = root().join(format!("{prefix}_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_dirs_are_fresh_and_beside_the_test_binary() {
        let (a, b) = (scratch_dir("one"), scratch_dir("one"));
        assert_ne!(a, b);
        assert!(a.is_dir() && b.is_dir());
        let exe_dir = std::env::current_exe().expect("exe");
        assert!(a.starts_with(exe_dir.parent().expect("dir")));
        assert!(!a.starts_with(std::env::temp_dir()));
        std::fs::remove_dir_all(&a).expect("cleanup");
        std::fs::remove_dir_all(&b).expect("cleanup");
    }
}
