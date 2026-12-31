//! Garbage collection of per-content data (ADR 0011 decision 6): when the
//! last entry referencing a hash goes away, its meta, photo, audio, video,
//! faces, tasks and thumbnail row go in the same transaction, its thumbnail files after commit
//! (only for hashes that had a row: files exist only while one claims them).

use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait,
    FromQueryResult, QueryFilter, Statement, TransactionTrait,
};
use uuid::Uuid;

use crate::entity::{audio, entry, meta, photo, storage, thumbnail, video};

/// Of `hashes`, delete the per-content data (meta, photo, audio, video,
/// faces with their embeddings,
/// thumbnail, tasks) of those no entry references any more, in the caller's
/// transaction (ADR 0011 decision 6). Returns the orphaned hashes that had a
/// `thumbnail` row, so their files can be removed after commit
/// ([`remove_thumbnails`]) — content without one has no files to remove.
pub(crate) async fn gc_hashes<C: ConnectionTrait>(
    db: &C,
    hashes: Vec<Vec<u8>>,
) -> Result<Vec<Vec<u8>>, DbErr> {
    let mut hashes = hashes;
    hashes.sort();
    hashes.dedup();
    let mut orphans = Vec::new();
    for hash in hashes {
        if !lock_referenced(db, &hash).await? {
            orphans.push(hash);
        }
    }
    if orphans.is_empty() {
        return Ok(orphans);
    }
    meta::Entity::delete_many()
        .filter(meta::Column::Hash.is_in(orphans.clone()))
        .exec(db)
        .await?;
    photo::Entity::delete_many()
        .filter(photo::Column::Hash.is_in(orphans.clone()))
        .exec(db)
        .await?;
    audio::Entity::delete_many()
        .filter(audio::Column::Hash.is_in(orphans.clone()))
        .exec(db)
        .await?;
    video::Entity::delete_many()
        .filter(video::Column::Hash.is_in(orphans.clone()))
        .exec(db)
        .await?;
    delete_faces(db, &orphans).await?;
    #[derive(FromQueryResult)]
    struct Claimed {
        hash: Vec<u8>,
    }
    let thumbnailed = Claimed::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM thumbnail WHERE hash = ANY($1) RETURNING hash",
        [orphans.clone().into()],
    ))
    .all(db)
    .await?;
    crate::job::queue::delete_for_hashes(db, &orphans).await?;
    Ok(thumbnailed.into_iter().map(|row| row.hash).collect())
}

/// Delete the faces of `hashes` (their `face_embedding` rows go by FK
/// cascade). A confirmed face was an exemplar suggestions may rest on, a
/// clustered one a cluster member: queue the re-match / re-clustering so
/// neither outlives it.
async fn delete_faces<C: ConnectionTrait>(db: &C, hashes: &[Vec<u8>]) -> Result<(), DbErr> {
    #[derive(FromQueryResult)]
    struct Gone {
        confirmed: bool,
        clustered: bool,
    }
    let gone = Gone::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM face WHERE hash = ANY($1) \
         RETURNING confirmed, cluster_id IS NOT NULL AS clustered",
        [hashes.to_vec().into()],
    ))
    .all(db)
    .await?;
    if gone.iter().any(|f| f.confirmed) {
        crate::job::queue::enqueue_face_rematch(db).await?;
    }
    if gone.iter().any(|f| f.clustered) {
        crate::job::queue::enqueue_face_cluster(db, crate::job::queue::CLUSTER_DEBOUNCE_SECS)
            .await?;
    }
    Ok(())
}

/// Take `hash`'s advisory lock ([`crate::job::queue::lock_hash`]) and tell
/// whether an entry still references it. Per-content data may only be
/// written while this is `true`, inside the same transaction: a GC that
/// dropped the last reference meanwhile would otherwise leave the rows
/// behind for good.
pub(crate) async fn lock_referenced<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
) -> Result<bool, DbErr> {
    crate::job::queue::lock_hash(db, hash).await?;
    Ok(entry::Entity::find()
        .filter(entry::Column::Hash.eq(hash.to_vec()))
        .one(db)
        .await?
        .is_some())
}

/// Re-run the per-content processing of `hash` of the detected
/// `content_type` (force mode of the per-file hash endpoint): `metadata`,
/// and the per-type work of `queue::enqueue_thumbnails` (`thumbnails` +
/// `analyze` + `faces` for an image, `audio_meta` for audio and video, and
/// cover-art `thumbnails` for audio). Re-armed under
/// [`lock_referenced`], so a GC
/// that dropped the last reference meanwhile does not leave a task for gone
/// content.
pub(crate) async fn requeue_content(
    db: &DatabaseConnection,
    hash: &[u8],
    content_type: &str,
) -> Result<(), DbErr> {
    use crate::job::queue::{self, OnExisting};
    let txn = db.begin().await?;
    if lock_referenced(&txn, hash).await? {
        let params = serde_json::json!({});
        queue::enqueue(
            &txn,
            hash,
            queue::KIND_METADATA,
            params,
            "",
            OnExisting::Rearm,
        )
        .await?;
        queue::enqueue_thumbnails(&txn, hash, content_type, OnExisting::Rearm).await?;
    }
    txn.commit().await
}

/// Best-effort removal of the thumbnails of garbage-collected content; call
/// after the transaction that dropped the last reference committed. Each
/// hash is re-checked under its lock: when a `thumbnail` row exists again
/// (the content came back and a worker stored fresh renditions meanwhile),
/// its files are kept, so presence never points at deleted files.
pub(crate) async fn remove_thumbnails(db: &DatabaseConnection, hashes: &[Vec<u8>]) {
    if hashes.is_empty() {
        return;
    }
    let dir = std::path::PathBuf::from(&crate::config::Config::get().thumbnail_storage);
    for hash in hashes {
        if let Err(e) = remove_unclaimed(db, &dir, hash).await {
            tracing::warn!(hash = %hex::encode(hash), error = %e, "Failed to remove thumbnails");
        }
    }
}

/// Unlink `hash`'s thumbnail files under its lock unless a `thumbnail` row
/// claims them; `thumbnail::store` writes under the same lock.
async fn remove_unclaimed(
    db: &DatabaseConnection,
    dir: &std::path::Path,
    hash: &[u8],
) -> anyhow::Result<()> {
    let txn = db.begin().await?;
    crate::job::queue::lock_hash(&txn, hash).await?;
    let claimed = thumbnail::Entity::find_by_id(hash.to_vec())
        .one(&txn)
        .await?
        .is_some();
    if !claimed {
        let hex = hex::encode(hash);
        for size in super::thumbnail::SIZES {
            let path = super::thumbnail::get_thumbnail_path(dir, &hex, size);
            match tokio::fs::remove_file(&path).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(hash = %hex, size, error = %e, "Failed to remove thumbnail")
                }
            }
        }
    }
    txn.commit().await?;
    Ok(())
}

/// Delete storage `storage_id` with all of its entry rows, garbage-collecting
/// the content only it referenced (the DB-level cascade alone would skip
/// that). Returns whether the storage existed.
///
/// The storage row is locked `FOR UPDATE` first, before any `entry` row —
/// the lock order of the write path (`lock.rs`): writes in flight (holding
/// it `FOR KEY SHARE`) finish first, later ones find the storage gone.
/// Deleting the rows first would deadlock with a write waiting for one.
pub async fn purge_storage(db: &DatabaseConnection, storage_id: Uuid) -> Result<bool, DbErr> {
    #[derive(FromQueryResult)]
    struct Deleted {
        id: Uuid,
        hash: Option<Vec<u8>>,
    }
    let txn = db.begin().await?;
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT 1 FROM storage WHERE id = $1 FOR UPDATE",
        [storage_id.into()],
    ))
    .await?;
    let rows = Deleted::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM entry WHERE storage_id = $1 RETURNING id, hash",
        [storage_id.into()],
    ))
    .all(&txn)
    .await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    crate::job::queue::delete_rehash_tasks(&txn, &ids).await?;
    let orphans = gc_hashes(&txn, rows.into_iter().filter_map(|r| r.hash).collect()).await?;
    let deleted = storage::Entity::delete_by_id(storage_id)
        .exec(&txn)
        .await?
        .rows_affected
        > 0;
    txn.commit().await?;
    remove_thumbnails(db, &orphans).await;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{runtime, test_db};

    /// Content nobody references is reported as such (callers then skip
    /// writing per-content rows), under the hash lock of a transaction.
    #[test]
    fn lock_referenced_is_false_for_unreferenced_content() {
        runtime().block_on(async {
            let db = test_db().await;
            let hash = format!("gc-unreferenced-{}", uuid::Uuid::new_v4()).into_bytes();
            let txn = db.begin().await.expect("begin");
            assert!(!lock_referenced(&txn, &hash).await.expect("lock"));
            txn.rollback().await.expect("rollback");
        });
    }

    /// A late GC leaves the files of a hash a worker stored again (its
    /// `thumbnail` row is back) and removes them once no row claims them.
    #[test]
    fn remove_unclaimed_keeps_files_a_thumbnail_row_claims() {
        runtime().block_on(async {
            let db = test_db().await;
            let hash = uuid::Uuid::new_v4()
                .as_bytes()
                .repeat(2)
                .into_iter()
                .collect::<Vec<u8>>();
            let dir = std::env::current_exe()
                .expect("exe")
                .with_file_name(format!("gc-thumbs-{}", uuid::Uuid::new_v4()));
            let path =
                super::super::thumbnail::get_thumbnail_path(&dir, &hex::encode(&hash), "mini");
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, b"webp").expect("write");
            let row = thumbnail::ActiveModel {
                hash: sea_orm::Set(hash.clone()),
                ..Default::default()
            };
            thumbnail::Entity::insert(row).exec(db).await.expect("row");

            remove_unclaimed(db, &dir, &hash).await.expect("remove");
            assert!(path.exists(), "a claimed rendition stays");

            thumbnail::Entity::delete_by_id(hash.clone())
                .exec(db)
                .await
                .expect("drop row");
            remove_unclaimed(db, &dir, &hash).await.expect("remove");
            assert!(!path.exists(), "an unclaimed rendition goes");
            std::fs::remove_dir_all(&dir).expect("cleanup");
        });
    }
}
