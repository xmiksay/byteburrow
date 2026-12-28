//! Stored thumbnails (#119): WebP renditions a processing worker rendered,
//! one file per size under `THUMBNAIL_STORAGE`, plus a `thumbnail` row per
//! hash that listings join ([`present`]). Core only validates, stores, serves
//! and garbage-collects them — it never decodes or encodes an image.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Context;
use byteburrow_worker::api::THUMBNAIL_SIZES;
use sea_orm::{ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter};
use sea_orm::{DatabaseTransaction, DbBackend, DbErr, Statement, TransactionTrait};
use uuid::Uuid;

use crate::entity::thumbnail;

/// Every thumbnail size name, smallest first.
pub const SIZES: [&str; THUMBNAIL_SIZES.len()] = {
    let mut names = [""; THUMBNAIL_SIZES.len()];
    let mut i = 0;
    while i < names.len() {
        names[i] = THUMBNAIL_SIZES[i].0;
        i += 1;
    }
    names
};

/// The size name of `s`, if it is one.
pub fn parse_size(s: &str) -> Option<&'static str> {
    SIZES.into_iter().find(|size| *size == s)
}

/// A content hash as the public route and the file names take it: exactly
/// 64 lowercase hex digits (SHA-256).
pub fn is_hex_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `{dir}/{h[0..4]}/{h[4..6]}/{h[6..]}_{size}.webp` for a [`is_hex_hash`]
/// hash.
pub fn get_thumbnail_path(thumbnail_dir: &Path, hash: &str, size: &str) -> PathBuf {
    thumbnail_dir
        .join(&hash[0..4])
        .join(&hash[4..6])
        .join(format!("{}_{size}.webp", &hash[6..]))
}

/// The hashes of `hashes` that have stored thumbnails — one query.
pub async fn present<C: ConnectionTrait>(
    db: &C,
    hashes: Vec<Vec<u8>>,
) -> Result<HashSet<Vec<u8>>, DbErr> {
    if hashes.is_empty() {
        return Ok(HashSet::new());
    }
    Ok(thumbnail::Entity::find()
        .filter(thumbnail::Column::Hash.is_in(hashes))
        .all(db)
        .await?
        .into_iter()
        .map(|row| row.hash)
        .collect())
}

/// Store a worker's validated renditions of `hash` (one per [`SIZES`]
/// name) and complete its task, in one transaction fenced like a metadata
/// result: under the hash lock, files only while an entry still references
/// the content (a GC takes the same lock before it removes the files), and
/// nothing at all once `worker_id` no longer holds `task_id` (`false`).
pub async fn store(
    db: &DatabaseConnection,
    dir: &Path,
    hash: &[u8],
    parts: &[(&'static str, Vec<u8>)],
    (task_id, worker_id): (Uuid, Uuid),
) -> anyhow::Result<bool> {
    anyhow::ensure!(hash.len() == 32, "not a SHA-256 content hash");
    let txn = db.begin().await?;
    // The hash lock before the task row, in the order a GC takes them.
    let referenced = super::lock_referenced(&txn, hash).await?;
    // Fenced before any file is written: a lost lease writes nothing.
    if !crate::job::queue::complete_for_worker(&txn, task_id, worker_id).await? {
        return Ok(false);
    }
    if !referenced {
        txn.commit().await?;
        return Ok(true);
    }
    place(txn, dir, hash, parts).await.map(|()| true)
}

/// Write `parts` into place, upsert the `thumbnail` row and commit `txn`
/// (which holds the hash lock). Every size is staged to a temp file first
/// and renamed into place only once all are staged. If a rename fails, a
/// first set is removed again, so no partial set is left without a row; a re-store over an existing row (force re-queue, retry)
/// keeps what it renamed — the new renditions are as valid as the ones they
/// replaced, and the row the rollback keeps still claims them.
async fn place(
    txn: DatabaseTransaction,
    dir: &Path,
    hash: &[u8],
    parts: &[(&'static str, Vec<u8>)],
) -> anyhow::Result<()> {
    let hex = hex::encode(hash);
    let existed = thumbnail::Entity::find_by_id(hash.to_vec())
        .one(&txn)
        .await?
        .is_some();
    let mut staged = Vec::with_capacity(parts.len());
    for (size, data) in parts {
        let path = get_thumbnail_path(dir, &hex, size);
        match stage(&path, data).await {
            Ok(tmp) => staged.push((tmp, path)),
            Err(e) => {
                discard(staged.iter().map(|(tmp, _)| tmp)).await;
                return Err(e).with_context(|| format!("writing thumbnail {hex}/{size}"));
            }
        }
    }
    let mut placed = Vec::with_capacity(staged.len());
    let outcome = async {
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO thumbnail (hash) VALUES ($1) \
             ON CONFLICT (hash) DO UPDATE SET created_at = now()",
            [hash.to_vec().into()],
        ))
        .await?;
        for (tmp, path) in &staged {
            tokio::fs::rename(tmp, path)
                .await
                .with_context(|| format!("placing thumbnail {}", path.display()))?;
            placed.push(path);
        }
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = outcome {
        discard(staged.iter().map(|(tmp, _)| tmp)).await;
        if !existed {
            discard(placed.into_iter()).await;
        }
        return Err(e);
    }
    // A failed commit keeps the placed files: the commit may have landed
    // (a connection lost after COMMIT), and a row claiming missing files
    // would never be re-rendered, while files without a row are only
    // orphans until the retried task stores them again.
    txn.commit().await?;
    Ok(())
}

/// Write `data` to a temp file next to `path` (creating its directory) and
/// return the temp file's path; nothing is left behind on failure.
async fn stage(path: &Path, data: &[u8]) -> std::io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("thumbnail path has no parent"))?;
    tokio::fs::create_dir_all(parent).await?;
    let tmp = parent.join(format!(".tmp-{}", Uuid::new_v4()));
    if let Err(e) = tokio::fs::write(&tmp, data).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    Ok(tmp)
}

/// Best-effort removal of `paths` (missing ones are fine).
async fn discard<'a>(paths: impl Iterator<Item = &'a PathBuf>) {
    for path in paths {
        let _ = tokio::fs::remove_file(path).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn paths_are_sharded_webp_files() {
        let p = get_thumbnail_path(Path::new("/thumbs"), HASH, "small");
        assert_eq!(
            p,
            Path::new(
                "/thumbs/0123/45/6789abcdef0123456789abcdef0123456789abcdef0123456789abcdef_small.webp"
            )
        );
    }

    #[test]
    fn only_full_lowercase_hex_hashes_and_known_sizes_pass() {
        assert!(is_hex_hash(HASH));
        assert!(!is_hex_hash(&HASH.to_uppercase()));
        assert!(!is_hex_hash(&HASH[1..]));
        assert!(!is_hex_hash(&format!("{}0", HASH)));
        assert!(!is_hex_hash(&format!("../{}", &HASH[3..])));
        assert_eq!(SIZES, ["mini", "small", "large"]);
        assert_eq!(parse_size("large"), Some("large"));
        assert_eq!(parse_size("huge"), None);
        assert_eq!(parse_size("../mini"), None);
    }

    #[tokio::test]
    async fn staging_writes_a_temp_and_discard_removes_it() {
        let dir = std::env::current_exe()
            .expect("exe")
            .with_file_name(format!("thumb-write-{}", Uuid::new_v4()));
        let path = get_thumbnail_path(&dir, HASH, "mini");
        let tmp = stage(&path, b"one").await.expect("stage");
        assert_eq!(tmp.parent(), path.parent());
        assert_eq!(std::fs::read(&tmp).expect("read"), b"one");
        assert!(!path.exists(), "not placed before the rename");
        discard([tmp.clone()].iter()).await;
        assert!(!tmp.exists());
        let siblings = std::fs::read_dir(path.parent().expect("parent"))
            .expect("list")
            .count();
        assert_eq!(siblings, 0, "no temp file left behind");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A rename that fails after others succeeded (a directory blocks the
    /// `large` file): a first set leaves no file and no row behind; a
    /// re-store keeps the row and the renditions it already placed.
    #[test]
    fn a_failed_placement_leaves_no_partial_first_set() {
        use crate::test_support::{runtime, test_db};
        runtime().block_on(async {
            let db = test_db().await;
            let dir = std::env::current_exe()
                .expect("exe")
                .with_file_name(format!("thumb-place-{}", Uuid::new_v4()));
            let parts = SIZES.map(|size| (size, format!("webp-{size}").into_bytes()));
            for existed in [false, true] {
                let hash = [*Uuid::new_v4().as_bytes(), *Uuid::new_v4().as_bytes()].concat();
                let hex = hex::encode(&hash);
                if existed {
                    let row = thumbnail::ActiveModel {
                        hash: sea_orm::Set(hash.clone()),
                        ..Default::default()
                    };
                    thumbnail::Entity::insert(row).exec(db).await.expect("row");
                }
                let blocker = get_thumbnail_path(&dir, &hex, "large");
                std::fs::create_dir_all(blocker.join("x")).expect("blocker");

                let txn = db.begin().await.expect("begin");
                let res = place(txn, &dir, &hash, &parts).await;
                assert!(res.is_err(), "the blocked rename fails the store");

                let row = thumbnail::Entity::find_by_id(hash.clone())
                    .one(db)
                    .await
                    .expect("find");
                assert_eq!(row.is_some(), existed, "the row only as it was");
                for size in ["mini", "small"] {
                    let path = get_thumbnail_path(&dir, &hex, size);
                    assert_eq!(path.exists(), existed, "{size} (existed: {existed})");
                }
                let temps = std::fs::read_dir(blocker.parent().expect("parent"))
                    .expect("list")
                    .filter_map(Result::ok)
                    .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
                    .count();
                assert_eq!(temps, 0, "no temp file left behind");
                thumbnail::Entity::delete_by_id(hash)
                    .exec(db)
                    .await
                    .expect("drop row");
            }
            std::fs::remove_dir_all(&dir).expect("cleanup");
        });
    }
}
