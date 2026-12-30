//! `put`, `mkdir` and `remove` of an S3 storage (ADR 0021 decision 5): the
//! ADR 0011 order — DB statements first, the backend step last before
//! commit — with S3 steps: completing the staged upload, writing markers.
//! Objects of removed paths are deleted after commit ([`Storage::s3_cleanup`]).

use chrono::{DateTime, SubsecRound, Utc};
use futures_util::Stream;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, FromQueryResult, Statement, TransactionTrait,
};
use std::io;

use super::{Staged, delete_all, stage};
use crate::entity::entry::{self, EntryType};
use crate::job::queue;
use crate::storage::gc::{gc_hashes, remove_thumbnails};
use crate::storage::rows::{NewRow, find_row, lock_path_row, norm, parent_of};
use crate::storage::write::{WriteError, already_exists, invalid};
use crate::storage::{Storage, detect, is_temp_name};

/// Paths cleaned up per transaction (each holds one advisory lock).
const CLEANUP_BATCH: usize = 256;

/// `a//b` would name the same object key as `a/b` (empty segments are
/// dropped from keys), so an S3 storage refuses such paths: two rows must
/// never share an object.
pub(super) fn check_segments(rel: &str) -> Result<(), WriteError> {
    if !rel.is_empty() && rel.split('/').any(str::is_empty) {
        return Err(invalid("empty path segment"));
    }
    Ok(())
}

/// Now, at the DB's microsecond precision.
pub(super) fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

impl Storage {
    /// [`Storage::put`] / `put_new` of an S3 storage: the body is staged
    /// (multipart upload, hashed while streaming), then the rows are written
    /// and the upload completed in one transaction. `put_new` (`!replace`)
    /// completes it with `If-None-Match: *` besides the path lock; a 412 (an
    /// object no row claims) is logged and replaced by `s3_finish`.
    pub(crate) async fn s3_write_file<S, B, E>(
        &self,
        db: &DatabaseConnection,
        path: &str,
        body: S,
        max_bytes: u64,
        replace: bool,
    ) -> Result<entry::Model, WriteError>
    where
        S: Stream<Item = Result<B, E>> + Unpin,
        B: AsRef<[u8]>,
        E: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let rel = norm(path).to_string();
        if rel.is_empty() || is_temp_name(&rel) {
            return Err(invalid("not a writable file path"));
        }
        check_segments(&rel)?;
        // Cheap checks before the body crosses the uplink; the
        // authoritative ones run again under the lock.
        match find_row(db, self.model.id, &rel).await? {
            Some(o) if o.entry_type == EntryType::Directory => {
                return Err(io::Error::from(io::ErrorKind::IsADirectory).into());
            }
            Some(_) if !replace => return Err(already_exists()),
            _ => {}
        }
        self.s3_require_dirs(db, &rel).await?;
        let client = self.s3_client()?;
        let staged = stage(client, client.key(&rel), body, max_bytes).await?;
        self.detached(db, |s, db| async move {
            s.s3_commit_put(&db, &rel, staged, replace).await
        })
        .await
    }

    async fn s3_commit_put(
        &self,
        db: &DatabaseConnection,
        rel: &str,
        mut staged: Staged,
        replace: bool,
    ) -> Result<entry::Model, WriteError> {
        let content_type = detect(rel, &staged.header);
        let hash = staged.hash.clone();
        let txn = db.begin().await?;
        let (parent_id, created) = self.ensure_ancestors_created(&txn, rel).await?;
        self.s3_require_dirs(&txn, rel).await?;
        let old = lock_path_row(&txn, self.model.id, rel).await?;
        if old
            .as_ref()
            .is_some_and(|o| o.entry_type == EntryType::Directory)
        {
            return Err(io::Error::from(io::ErrorKind::IsADirectory).into());
        }
        if !replace && old.is_some() {
            return Err(already_exists());
        }
        let stale: Vec<Vec<u8>> = old
            .and_then(|o| o.hash)
            .filter(|h| *h != hash)
            .into_iter()
            .collect();
        let mut touched: Vec<&[u8]> = stale.iter().map(Vec::as_slice).collect();
        touched.push(&hash);
        queue::lock_hashes(&txn, &touched).await?;
        let row = self
            .upsert_row(
                &txn,
                NewRow {
                    path: rel,
                    parent_id,
                    entry_type: EntryType::File,
                    size: staged.size as i64,
                    modified_at: now(),
                    hash: Some(hash.clone()),
                    content_type: Some(content_type),
                },
            )
            .await?;
        let orphans = gc_hashes(&txn, stale).await?;
        queue::enqueue_content(&txn, &hash, content_type).await?;
        // The backend last: markers, then the object appears at its key. A
        // replace whose commit fails after `finish` — or whose `finish`
        // succeeded on the server while its response was lost, so the
        // transaction rolls back — leaves the new bytes under the old row
        // (ADR 0021 Consequences: no scan repairs it).
        let client = self.s3_client()?;
        self.s3_markers(&created).await?;
        s3_finish(client, &mut staged, rel, replace).await?;
        txn.commit().await?;
        remove_thumbnails(db, &orphans).await;
        queue::wake();
        Ok(row)
    }

    /// [`Storage::mkdir`] of an S3 storage: rows, then marker objects.
    pub(crate) async fn s3_mkdir(
        &self,
        db: &DatabaseConnection,
        path: &str,
    ) -> Result<entry::Model, WriteError> {
        let rel = norm(path);
        if rel.is_empty() {
            return Err(invalid("cannot create the storage root"));
        }
        if is_temp_name(rel) {
            return Err(invalid("reserved file name"));
        }
        check_segments(rel)?;
        let txn = db.begin().await?;
        let (parent_id, mut created) = self.ensure_ancestors_created(&txn, rel).await?;
        self.s3_require_dirs(&txn, rel).await?;
        let row = match lock_path_row(&txn, self.model.id, rel).await? {
            Some(old) if old.entry_type == EntryType::Directory => old,
            Some(_) => return Err(already_exists()),
            None => {
                created.push(rel.to_string());
                self.upsert_row(
                    &txn,
                    NewRow {
                        path: rel,
                        parent_id,
                        entry_type: EntryType::Directory,
                        size: 0,
                        modified_at: now(),
                        hash: None,
                        content_type: None,
                    },
                )
                .await?
            }
        };
        self.s3_markers(&created).await?;
        txn.commit().await?;
        Ok(row)
    }

    /// [`Storage::remove`] of an S3 storage: the rows go (and commit), then
    /// the objects. Only a path without a row is `NotFound`.
    pub(crate) async fn s3_remove(
        &self,
        db: &DatabaseConnection,
        path: &str,
    ) -> Result<(), WriteError> {
        let rel = norm(path);
        if rel.is_empty() {
            return Err(invalid("cannot remove the storage root"));
        }
        if is_temp_name(rel) {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        let txn = db.begin().await?;
        let deleted = self.delete_subtree(&txn, rel).await?;
        if deleted.is_empty() {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        let hashes = deleted.iter().filter_map(|d| d.hash.clone()).collect();
        let orphans = gc_hashes(&txn, hashes).await?;
        txn.commit().await?;
        remove_thumbnails(db, &orphans).await;
        let gone = deleted.into_iter().map(|d| (d.is_dir(), d.path)).collect();
        self.s3_cleanup(db, gone).await;
        Ok(())
    }

    /// Delete the objects (files) and markers (directories) of `paths`,
    /// which a committed transaction removed or moved away — skipping any
    /// that has a row again. Each batch holds the advisory locks (the ones
    /// `lock_path_row` takes for a path without a row) of its paths *and of
    /// their ancestors*: a put or mkdir of the same path locks that path, a
    /// move or copy of a subtree locks its destination root — an ancestor
    /// of every path it creates — so a concurrent write that recreates one
    /// of the paths waits, then is seen as live and never deleted.
    /// Failures leave invisible garbage and are only logged.
    pub(crate) async fn s3_cleanup(&self, db: &DatabaseConnection, mut paths: Vec<(bool, String)>) {
        paths.sort_by(|a, b| a.1.cmp(&b.1));
        for batch in paths.chunks(CLEANUP_BATCH) {
            if let Err(e) = self.s3_cleanup_batch(db, batch).await {
                tracing::warn!(storage = %self.model.id, error = %e, count = batch.len(),
                    "Deleting S3 objects of removed entries failed; left as garbage");
            }
        }
    }

    async fn s3_cleanup_batch(
        &self,
        db: &DatabaseConnection,
        batch: &[(bool, String)],
    ) -> Result<(), WriteError> {
        #[derive(FromQueryResult)]
        struct Live {
            path: String,
        }
        let id = self.model.id;
        let paths: Vec<String> = batch.iter().map(|(_, p)| p.clone()).collect();
        let keys: Vec<String> = lock_paths(&paths)
            .into_iter()
            .map(|p| format!("{id}:{p}"))
            .collect();
        let txn = db.begin().await?;
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_xact_lock(hashtextextended(k, 1)) \
             FROM unnest($1::text[]) WITH ORDINALITY AS t(k, n) ORDER BY n",
            [keys.into()],
        ))
        .await?;
        let live: Vec<String> = Live::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT path FROM entry WHERE storage_id = $1 AND path = ANY($2)",
            [id.into(), paths.into()],
        ))
        .all(&txn)
        .await?
        .into_iter()
        .map(|l| l.path)
        .collect();
        let client = self.s3_client()?;
        let gone = batch.iter().filter(|(_, p)| !live.contains(p));
        let files = gone
            .clone()
            .filter(|(dir, _)| !dir)
            .map(|(_, p)| client.key(p))
            .collect();
        delete_all(client, files).await?;
        // Deepest first: a store backed by directories removes empty ones.
        for (_, dir) in gone.filter(|(dir, _)| *dir).rev() {
            client.delete_marker(dir).await?;
        }
        txn.commit().await?;
        Ok(())
    }

    /// Write the marker objects of `dirs`.
    pub(super) async fn s3_markers(&self, dirs: &[String]) -> io::Result<()> {
        let client = self.s3_client()?;
        for dir in dirs {
            client.put_marker(dir).await?;
        }
        Ok(())
    }

    /// Every ancestor of `rel` is a directory (its rows are locked by
    /// `ensure_ancestors`); a file in the way is `NotADirectory`, as on disk.
    pub(super) async fn s3_require_dirs<C: ConnectionTrait>(
        &self,
        db: &C,
        rel: &str,
    ) -> Result<(), WriteError> {
        let mut ancestors = Vec::new();
        let mut at = parent_of(rel);
        while let Some(dir) = at {
            ancestors.push(dir.to_string());
            at = parent_of(dir);
        }
        if ancestors.is_empty() {
            return Ok(());
        }
        let blocked = db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT 1 AS x FROM entry WHERE storage_id = $1 AND path = ANY($2) \
                 AND entry_type <> 'directory' LIMIT 1",
                [self.model.id.into(), ancestors.into()],
            ))
            .await?;
        match blocked {
            Some(_) => Err(io::Error::from(io::ErrorKind::NotADirectory).into()),
            None => Ok(()),
        }
    }
}

/// Complete `staged` at `rel`'s key. A `put_new` (`!replace`) completes it
/// with `If-None-Match: *` on top of the path lock it holds; since that lock
/// found no row, an object the server still has at the key is one no entry
/// claims (a cleanup that failed) and is replaced, as before #131 — logged.
async fn s3_finish(
    client: &super::Client,
    staged: &mut Staged,
    rel: &str,
    replace: bool,
) -> io::Result<()> {
    match staged.finish(client, !replace).await {
        Err(e) if !replace && e.kind() == io::ErrorKind::AlreadyExists => {
            tracing::warn!(key = %client.key(rel),
                "An S3 object no entry claims was at the key of a new file; replacing it");
            staged.finish(client, false).await
        }
        other => other,
    }
}

/// Every path of `paths` and each of its ancestors (not the root), once,
/// in byte order — the one order every cleanup batch locks in.
fn lock_paths(paths: &[String]) -> Vec<&str> {
    let mut out = std::collections::BTreeSet::new();
    for path in paths {
        let mut at = Some(path.as_str());
        while let Some(p) = at {
            if !out.insert(p) {
                break;
            }
            at = parent_of(p);
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn interior_empty_segments_are_refused() {
        assert!(super::check_segments("a//b").is_err());
        assert!(super::check_segments("a/b").is_ok());
        assert!(super::check_segments("a").is_ok());
        assert!(
            super::check_segments("").is_ok(),
            "the root is checked elsewhere"
        );
    }

    #[test]
    fn cleanup_locks_each_path_and_its_ancestors_once_in_byte_order() {
        let paths = ["x/a/b".to_string(), "x/a/c".into(), "x-y".into()];
        assert_eq!(
            super::lock_paths(&paths),
            ["x", "x-y", "x/a", "x/a/b", "x/a/c"]
        );
        assert!(super::lock_paths(&[]).is_empty());
    }
}
