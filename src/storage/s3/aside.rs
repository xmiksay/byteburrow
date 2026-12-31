//! Overwriting rename/copy (WebDAV `Overwrite: T`) of an S3 storage (ADR
//! 0021 decision 5). Inside the move's transaction — the destination's rows
//! deleted, its locks held — the destination's objects are *set aside*:
//! copied under a hidden temp prefix, then deleted from their keys, so the
//! source's copies never land on (or next to) live objects. A failure before
//! commit puts them back ([`Storage::s3_undo`]); after commit the set-aside
//! copies are deleted. A destination is never lost: a restore that fails
//! keeps the set-aside copies and logs where they are, and a crash before
//! commit leaves them for the recovery at `serve` startup (`recover.rs`).
//! When the destination is a directory, the set-aside root also holds a
//! record of its path ([`DEST_RECORD`]), written before anything is moved:
//! the recovery rewrites the markers of that directory's rows from it, also
//! when the destination held only empty directories.

use bytes::Bytes;
use std::collections::HashSet;
use std::io;
use std::sync::{LazyLock, Mutex, MutexGuard};

use super::upload::copy;
use super::{Client, delete_all};
use crate::storage::rows::Deleted;
use crate::storage::{Storage, TMP_PREFIX};

/// The name, inside a set-aside root, of the object whose body is the path
/// of the replaced destination directory. No storage path is a temp name,
/// so no set-aside object has it.
pub(super) static DEST_RECORD: LazyLock<String> = LazyLock::new(|| format!("{TMP_PREFIX}dest"));

/// The objects of a replaced destination, set aside under `root`.
pub(super) struct Aside {
    /// Storage-relative temp directory, `.byteburrow-upload-ow-{uuid}`.
    root: String,
    /// Files whose objects were copied to `root` (absent objects skipped),
    /// with their rows' sizes.
    files: Vec<(String, i64)>,
    /// Directories whose markers were deleted, parents first.
    dirs: Vec<String>,
}

/// The set-aside roots of overwrites running in this process: the startup
/// recovery (`recover.rs`) leaves them alone.
static ACTIVE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn active() -> MutexGuard<'static, HashSet<String>> {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether set-aside root `root` belongs to an overwrite still running.
pub(super) fn in_use(root: &str) -> bool {
    active().contains(root)
}

impl Drop for Aside {
    fn drop(&mut self) {
        active().remove(&self.root);
    }
}

impl Aside {
    fn new(dirs: Vec<String>) -> Self {
        let root = format!("{TMP_PREFIX}ow-{}", uuid::Uuid::new_v4());
        active().insert(root.clone());
        Self {
            root,
            files: Vec::new(),
            dirs,
        }
    }

    fn backup(&self, path: &str) -> String {
        format!("{}/{path}", self.root)
    }

    /// The set-aside copies and the destination record, if any.
    fn backups(&self, client: &Client) -> Vec<String> {
        let record = (!self.dirs.is_empty()).then(|| self.backup(&DEST_RECORD));
        self.files
            .iter()
            .map(|(f, _)| self.backup(f))
            .chain(record)
            .map(|p| client.key(&p))
            .collect()
    }
}

impl Storage {
    /// Set the objects of the deleted destination rows `dest` (the subtree
    /// at `to`, parents first) aside; `None` when there is no destination.
    /// On an error nothing is left changed.
    pub(super) async fn s3_set_aside(
        &self,
        dest: &[Deleted],
        to: &str,
    ) -> io::Result<Option<Aside>> {
        if dest.is_empty() {
            return Ok(None);
        }
        let client = self.s3_client()?;
        let mut aside = Aside::new(
            dest.iter()
                .filter(|d| d.is_dir())
                .map(|d| d.path.clone())
                .collect(),
        );
        // The destination's own path, never a row's: any directory row
        // means the destination is a directory.
        if !aside.dirs.is_empty() {
            let record = client.key(&aside.backup(&DEST_RECORD));
            let body = Bytes::from(to.to_owned());
            client.s3().put_object(&record, body, false).await?;
        }
        for file in dest.iter().filter(|d| !d.is_dir()) {
            let backup = client.key(&aside.backup(&file.path));
            match copy(client, &client.key(&file.path), &backup, file.size).await {
                Ok(()) => aside.files.push((file.path.clone(), file.size)),
                // A row without its object: nothing to keep.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    self.s3_drop_aside(&aside).await;
                    return Err(e);
                }
            }
        }
        let originals = aside.files.iter().map(|(f, _)| client.key(f)).collect();
        let cleared = async {
            delete_all(client, originals).await?;
            for dir in aside.dirs.iter().rev() {
                client.delete_marker(dir).await?;
            }
            io::Result::Ok(())
        }
        .await;
        if let Err(e) = cleared {
            self.s3_restore(aside).await;
            return Err(e);
        }
        Ok(Some(aside))
    }

    /// A rename/copy failed before commit, its locks still held: delete the
    /// objects and markers it wrote at `targets` (no row pointed at them, or
    /// the destination's were set aside) and restore `aside`.
    pub(super) async fn s3_undo(&self, targets: &[(bool, String)], aside: Option<Aside>) {
        let undone = async {
            let client = self.s3_client()?;
            let files = targets
                .iter()
                .filter(|(dir, _)| !dir)
                .map(|(_, p)| client.key(p))
                .collect();
            delete_all(client, files).await?;
            for (_, dir) in targets.iter().filter(|(dir, _)| *dir).rev() {
                client.delete_marker(dir).await?;
            }
            io::Result::Ok(())
        }
        .await;
        if let Err(e) = undone {
            tracing::warn!(storage = %self.model.id, error = %e,
                "Deleting the copies of a failed S3 move failed; left as garbage");
        }
        if let Some(aside) = aside {
            self.s3_restore(aside).await;
        }
    }

    /// Put set-aside objects back at their keys (markers parents first),
    /// then delete the set-aside copies. On an error they stay, logged.
    async fn s3_restore(&self, aside: Aside) {
        let restored = async {
            let client = self.s3_client()?;
            for dir in &aside.dirs {
                client.put_marker(dir).await?;
            }
            for (file, size) in &aside.files {
                let backup = client.key(&aside.backup(file));
                copy(client, &backup, &client.key(file), *size).await?;
            }
            io::Result::Ok(())
        }
        .await;
        match restored {
            Ok(()) => self.s3_drop_aside(&aside).await,
            Err(e) => tracing::error!(storage = %self.model.id, error = %e, kept = %aside.root,
                "Restoring the destination of a failed S3 overwrite failed; \
                 its objects are kept under the temp prefix"),
        }
    }

    /// Delete the set-aside copies (after commit, or once restored).
    pub(super) async fn s3_drop_aside(&self, aside: &Aside) {
        let dropped = async {
            let client = self.s3_client()?;
            delete_all(client, aside.backups(client)).await
        }
        .await;
        if let Err(e) = dropped {
            tracing::warn!(storage = %self.model.id, error = %e, root = %aside.root,
                "Deleting set-aside S3 objects failed; left as garbage");
        }
    }

    /// The commit of an overwriting rename/copy failed: whether it took
    /// effect is unknown, so the set-aside copies are kept (logged).
    pub(super) fn s3_keep_aside(&self, aside: Option<Aside>) {
        if let Some(aside) = aside {
            tracing::error!(storage = %self.model.id, kept = %aside.root,
                "Commit of an S3 overwrite failed; the replaced objects are kept under the temp prefix");
        }
    }
}
