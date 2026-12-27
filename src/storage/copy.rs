//! `Storage::copy` — part of the single write path (`write.rs`).

use std::collections::HashMap;
use std::io;
use std::path::Path;

use sea_orm::{DatabaseConnection, TransactionTrait};
use tokio::fs;

use super::Storage;
use super::rows::{NewRow, find_row, gc_hashes, norm, parent_of, remove_thumbnails, same_stat};
use super::write::{WriteError, check_pair, remove_fs};
use crate::job::queue;

impl Storage {
    /// Copy a file or directory tree to `to` (replacing what is there). Rows
    /// of copied files carry the source's hash when the source row is
    /// current, so the copy needs no processing (ADR 0011 decision 1).
    pub async fn copy(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
    ) -> Result<(), WriteError> {
        let (from, to) = (norm(from), norm(to));
        check_pair(from, to)?;
        if from == to {
            return Ok(());
        }
        let (src_full, _) = self.resolve_entry(from).await?;
        let dst_full = self.prepare_destination(to).await?;
        let dst_exists = self.stat_entry(to).await.is_ok();

        let txn = db.begin().await?;
        let top_parent = self.ensure_ancestors(&txn, to).await?;
        let mut stale = Vec::new();
        if dst_exists {
            stale = self.delete_rows(&txn, to).await?;
            remove_fs(&dst_full).await?;
        }
        let pairs = copy_tree(&src_full, &dst_full, from, to).await?;
        let mut ids: HashMap<String, i32> = HashMap::new();
        for (src_rel, dst_rel) in pairs {
            let stat = self.stat_entry(&dst_rel).await?;
            let parent_id = if dst_rel == to {
                top_parent
            } else {
                parent_of(&dst_rel).and_then(|p| ids.get(p).copied())
            };
            let hash = if stat.is_dir() {
                None
            } else {
                self.current_hash(&txn, &src_rel).await?
            };
            let row = self
                .upsert_row(
                    &txn,
                    NewRow {
                        path: &dst_rel,
                        parent_id,
                        entry_type: stat.entry_type,
                        size: stat.size as i64,
                        modified_at: stat.modified_at.naive_utc(),
                        hash: hash.clone(),
                    },
                )
                .await?;
            if !stat.is_dir() {
                match &hash {
                    Some(h) => queue::enqueue_content(&txn, h).await?,
                    None => queue::enqueue_rehash(&txn, row.id).await?,
                }
            }
            ids.insert(dst_rel, row.id);
        }
        let orphans = gc_hashes(&txn, stale).await?;
        txn.commit().await?;
        remove_thumbnails(&orphans).await;
        queue::wake();
        Ok(())
    }

    /// The source row's hash, if the row still describes the file on disk.
    async fn current_hash<C: sea_orm::ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
    ) -> Result<Option<Vec<u8>>, WriteError> {
        let Some(row) = find_row(db, self.model.id, path).await? else {
            return Ok(None);
        };
        let stat = self.stat_entry(path).await?;
        Ok(row.hash.clone().filter(|_| same_stat(&row, &stat)))
    }
}

/// Copy `src` (file or tree) to `dst`; returns the copied `(src_rel,
/// dst_rel)` pairs, parents before children.
async fn copy_tree(
    src: &Path,
    dst: &Path,
    src_rel: &str,
    dst_rel: &str,
) -> io::Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    let mut stack = vec![(
        src.to_path_buf(),
        dst.to_path_buf(),
        src_rel.to_string(),
        dst_rel.to_string(),
    )];
    while let Some((s, d, s_rel, d_rel)) = stack.pop() {
        if fs::metadata(&s).await?.is_dir() {
            fs::create_dir_all(&d).await?;
            pairs.push((s_rel.clone(), d_rel.clone()));
            let mut read_dir = fs::read_dir(&s).await?;
            while let Some(child) = read_dir.next_entry().await? {
                let name = child.file_name().to_string_lossy().into_owned();
                stack.push((
                    child.path(),
                    d.join(&name),
                    format!("{s_rel}/{name}"),
                    format!("{d_rel}/{name}"),
                ));
            }
        } else {
            fs::copy(&s, &d).await?;
            pairs.push((s_rel, d_rel));
        }
    }
    Ok(pairs)
}
