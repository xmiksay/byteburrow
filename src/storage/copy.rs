//! `Storage::copy` — part of the single write path (`write.rs`).

use std::collections::HashMap;
use std::io;
use std::path::Path;
use uuid::Uuid;

use sea_orm::DatabaseConnection;
use tokio::fs;

use super::gc::{gc_hashes, remove_thumbnails};
use super::rename::check_pair;
use super::rows::{NewRow, find_row, lock_path_row, norm, parent_of, same_stat};
use super::temp::{TMP_PREFIX, TempGuard, temp_path};
use super::write::{WriteError, remove_fs};
use super::{EntryStat, Storage, entry_stat};
use crate::job::queue;

impl Storage {
    /// Copy a file or directory tree to `to`. An existing destination is
    /// replaced only with `overwrite` (as in [`Self::rename`]). Rows of
    /// copied files carry the source's hash when the source row is current,
    /// so the copy needs no processing (ADR 0011 decision 1). The tree is
    /// copied to a temp sibling first, so the transaction (and its locks)
    /// only spans the swap into place, not the copying.
    pub async fn copy(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> Result<(), WriteError> {
        let (from, to) = (from.to_string(), to.to_string());
        self.detached(db, move |s, db| async move {
            s.copy_now(&db, &from, &to, overwrite).await
        })
        .await
    }

    async fn copy_now(
        &self,
        db: &DatabaseConnection,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> Result<(), WriteError> {
        if self.is_s3() {
            return self.s3_copy(db, from, to, overwrite).await;
        }
        let (from, to) = (norm(from), norm(to));
        check_pair(from, to)?;
        if from == to {
            return Ok(());
        }
        let (src_full, _) = self.resolve_entry(from).await?;
        let dst_full = self.prepare_destination(to).await?;
        self.destination_stat(to, overwrite).await?; // fail before copying
        let dir = dst_full
            .parent()
            .ok_or_else(|| super::write::invalid("no parent directory"))?;
        let mut tmp = TempGuard::new(temp_path(dir));
        let pairs = copy_tree(&src_full, tmp.path(), from, to).await?;

        let txn = self.begin_write(db).await?;
        let top_parent = self.ensure_ancestors(&txn, to).await?;
        lock_path_row(&txn, self.model.id, to).await?;
        // Re-checked under the destination lock (the copy took a while).
        let dst_exists = self.destination_stat(to, overwrite).await?.is_some();
        let stale = self.delete_rows(&txn, to).await?;
        let mut hashes = Vec::with_capacity(pairs.len());
        for (src_rel, _, src_stat) in &pairs {
            hashes.push(match src_stat.is_dir() {
                true => None,
                false => self.current_hash(&txn, src_rel, src_stat).await?,
            });
        }
        let touched: Vec<&[u8]> = stale
            .iter()
            .chain(hashes.iter().flatten())
            .map(Vec::as_slice)
            .collect();
        queue::lock_hashes(&txn, &touched).await?;
        let mut ids: HashMap<String, Uuid> = HashMap::new();
        for ((_, dst_rel, _), hash) in pairs.into_iter().zip(hashes) {
            // Stat the copy where it still is (the temp tree).
            let in_tmp = match dst_rel.strip_prefix(&format!("{to}/")) {
                Some(rest) => tmp.path().join(rest),
                None => tmp.path().to_path_buf(),
            };
            let stat = entry_stat(&fs::symlink_metadata(&in_tmp).await?);
            // Typed from the copy's own bytes under its new name: the name
            // may refine the detection differently from the source's.
            let content_type = match stat.is_dir() {
                true => None,
                false => {
                    let header = super::read_prefix(&in_tmp, super::SNIFF_LEN).await?;
                    Some(super::detect(&dst_rel, &header, stat.size))
                }
            };
            let parent_id = if dst_rel == to {
                top_parent
            } else {
                parent_of(&dst_rel).and_then(|p| ids.get(p).copied())
            };
            let row = self
                .upsert_row(
                    &txn,
                    NewRow {
                        path: &dst_rel,
                        parent_id,
                        entry_type: stat.entry_type,
                        size: stat.size as i64,
                        modified_at: stat.modified_at,
                        hash: hash.clone(),
                        content_type,
                    },
                )
                .await?;
            if let Some(content_type) = content_type {
                match &hash {
                    Some(h) => queue::enqueue_content(&txn, h, content_type).await?,
                    None => {
                        queue::enqueue_rehash(
                            &txn,
                            row.id,
                            stat.size,
                            stat.modified_at,
                            queue::OnExisting::RearmIfChanged,
                        )
                        .await?
                    }
                }
            }
            ids.insert(dst_rel, row.id);
        }
        let orphans = gc_hashes(&txn, stale).await?;
        // The filesystem last, so a failing statement above leaves it as is.
        if dst_exists {
            remove_fs(&dst_full).await?;
        }
        fs::rename(tmp.path(), &dst_full).await?;
        tmp.disarm();
        txn.commit().await?;
        remove_thumbnails(db, &orphans).await;
        queue::wake();
        Ok(())
    }

    /// The source row's hash, if the row still describes the file on disk
    /// and the file is unchanged since it was copied (`copied`).
    async fn current_hash<C: sea_orm::ConnectionTrait>(
        &self,
        db: &C,
        path: &str,
        copied: &EntryStat,
    ) -> Result<Option<Vec<u8>>, WriteError> {
        let Some(row) = find_row(db, self.model.id, path).await? else {
            return Ok(None);
        };
        let Ok(stat) = self.stat_entry(path).await else {
            return Ok(None); // gone meanwhile: hash the copy instead
        };
        let current = stat == *copied && same_stat(&row, &stat);
        Ok(row.hash.clone().filter(|_| current))
    }
}

/// Copy `src` (file or tree) to `dst`; returns the copied `(src_rel,
/// dst_rel, source stat before copying)`, parents before children.
/// Symlinks inside the tree are skipped, never followed: one pointing
/// outside the storage must not pull foreign content in, and one pointing at
/// an ancestor must not recurse forever (the scan does not descend into them
/// either). Special files and in-flight temps are skipped too.
async fn copy_tree(
    src: &Path,
    dst: &Path,
    src_rel: &str,
    dst_rel: &str,
) -> io::Result<Vec<(String, String, EntryStat)>> {
    let mut pairs = Vec::new();
    let mut stack = vec![(
        src.to_path_buf(),
        dst.to_path_buf(),
        src_rel.to_string(),
        dst_rel.to_string(),
    )];
    while let Some((s, d, s_rel, d_rel)) = stack.pop() {
        let meta = fs::symlink_metadata(&s).await?;
        if !meta.is_dir() && !meta.is_file() {
            continue; // symlink, fifo, socket, device
        }
        if meta.is_dir() {
            fs::create_dir_all(&d).await?;
            pairs.push((s_rel.clone(), d_rel.clone(), entry_stat(&meta)));
            let mut read_dir = fs::read_dir(&s).await?;
            while let Some(child) = read_dir.next_entry().await? {
                let name = child.file_name().to_string_lossy().into_owned();
                if name.starts_with(TMP_PREFIX) {
                    continue;
                }
                stack.push((
                    child.path(),
                    d.join(&name),
                    format!("{s_rel}/{name}"),
                    format!("{d_rel}/{name}"),
                ));
            }
        } else {
            fs::copy(&s, &d).await?;
            pairs.push((s_rel, d_rel, entry_stat(&meta)));
        }
    }
    Ok(pairs)
}
