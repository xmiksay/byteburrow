//! In-flight temp files and trees of the write path (`write.rs`, `copy.rs`):
//! created next to their target, renamed into place, and removed by a drop
//! guard when the operation fails or its future is dropped (client
//! disconnect, shutdown). What a crash leaves behind is swept by the scan.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Name prefix of in-flight uploads and copies (temp file or tree next to
/// the target). The reconcilers (inotify, scan) skip such names.
pub const TMP_PREFIX: &str = ".byteburrow-upload-";

/// Age after which the scan removes a leftover temp file or tree.
const STALE_AFTER: Duration = Duration::from_secs(24 * 3600);

/// Whether any component of `path` is an in-flight temp name (the temp
/// itself or something inside a temp tree).
pub fn is_temp_name(path: &str) -> bool {
    path.split('/').any(|name| name.starts_with(TMP_PREFIX))
}

/// A fresh temp path in `dir`.
pub(super) fn temp_path(dir: &Path) -> PathBuf {
    dir.join(format!("{TMP_PREFIX}{}", uuid::Uuid::new_v4()))
}

/// Removes its temp file or tree on drop unless [`Self::disarm`]ed.
pub(crate) struct TempGuard(Option<PathBuf>);

impl TempGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    pub(crate) fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or(Path::new(""))
    }

    /// The temp was renamed into place: nothing to clean up.
    pub(crate) fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        let Some(path) = self.0.take() else { return };
        // A tree can be large: delete off the async worker when possible.
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(move || remove_blocking(&path));
            }
            Err(_) => remove_blocking(&path),
        }
    }
}

fn remove_blocking(path: &Path) {
    let result = match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(_) => return,
    };
    if let Err(e) = result {
        tracing::warn!(path = %path.display(), error = %e, "Failed to remove temp file");
    }
}

/// Whether a temp entry last modified at `modified` is a leftover (older
/// than a day) rather than an upload in progress.
pub(crate) fn is_stale(modified: SystemTime, now: SystemTime) -> bool {
    now.duration_since(modified)
        .is_ok_and(|age| age > STALE_AFTER)
}

/// Remove `full` (a temp file or tree found by the scan) when it is stale.
pub(super) async fn sweep_if_stale(full: &Path) {
    let Ok(meta) = tokio::fs::symlink_metadata(full).await else {
        return;
    };
    let stale = meta
        .modified()
        .is_ok_and(|m| is_stale(m, SystemTime::now()));
    if stale {
        tracing::info!(path = %full.display(), "Removing leftover temp file");
        let path = full.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || remove_blocking(&path)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_names_are_recognized_in_any_component() {
        assert!(is_temp_name(".byteburrow-upload-123"));
        assert!(is_temp_name("a/b/.byteburrow-upload-x"));
        assert!(is_temp_name("a/.byteburrow-upload-x/child"));
        assert!(!is_temp_name("photo.jpg"));
        assert!(!is_temp_name("a/byteburrow-upload-x"));
    }

    #[test]
    fn only_day_old_temps_are_stale() {
        let now = SystemTime::now();
        assert!(!is_stale(now - Duration::from_secs(60), now));
        assert!(is_stale(now - Duration::from_secs(25 * 3600), now));
        // A clock skewed into the future is not stale.
        assert!(!is_stale(now + Duration::from_secs(60), now));
    }

    #[tokio::test]
    async fn guard_removes_unless_disarmed() {
        let dir = std::env::temp_dir().join(format!("bb_temp_guard_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("tree/sub")).unwrap();
        std::fs::write(dir.join("tree/sub/f"), b"x").unwrap();
        std::fs::write(dir.join("kept"), b"x").unwrap();
        drop(TempGuard::new(dir.join("tree")));
        let mut kept = TempGuard::new(dir.join("kept"));
        kept.disarm();
        drop(kept);
        // Removal runs on the blocking pool; give it a moment.
        for _ in 0..100 {
            if !dir.join("tree").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!dir.join("tree").exists());
        assert!(dir.join("kept").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
