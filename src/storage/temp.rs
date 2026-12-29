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

/// Rename `from` to `to` unless something (a dangling symlink included) is
/// at `to`: `AlreadyExists` then, and `to` is untouched. `renameat2` with
/// `RENAME_NOREPLACE` makes the check and the rename one atomic step, so a
/// file created at `to` outside ByteBurrow meanwhile is never replaced; a
/// file system without it (EINVAL, e.g. vfat) falls back to check + rename.
pub(super) async fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    let (from, to) = (from.to_path_buf(), to.to_path_buf());
    tokio::task::spawn_blocking(move || rename_noreplace_blocking(&from, &to))
        .await
        .map_err(std::io::Error::other)?
}

fn rename_noreplace_blocking(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from_c = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let to_c = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both pointers are NUL-terminated strings that outlive the call.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EINVAL | libc::ENOSYS) => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        _ => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rename_noreplace_never_replaces() {
        let dir = std::env::temp_dir().join(format!("bb_noreplace_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), b"new").unwrap();
        std::fs::write(dir.join("taken"), b"old").unwrap();
        std::os::unix::fs::symlink(dir.join("nowhere"), dir.join("dangling")).unwrap();
        for target in ["taken", "dangling"] {
            let err = rename_noreplace(&dir.join("a"), &dir.join(target))
                .await
                .expect_err("an occupied name is refused");
            assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        }
        assert_eq!(std::fs::read(dir.join("taken")).unwrap(), b"old");
        rename_noreplace(&dir.join("a"), &dir.join("free"))
            .await
            .expect("a free name");
        assert_eq!(std::fs::read(dir.join("free")).unwrap(), b"new");
        assert!(!dir.join("a").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
