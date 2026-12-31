use anyhow::Context;
use byteburrow_worker::exif::{self, ExifMetadata};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    QueryOrder, Statement, TransactionTrait,
};
use tracing::info;

use super::queue;
use crate::entity::entry;
use crate::storage::{SNIFF_LEN, Storage, detect, same_stat};
use uuid::Uuid;

/// Where the bytes of a piece of content can be read right now.
pub(crate) enum Source {
    /// No entry references the content any more (garbage-collected
    /// meanwhile): nothing to do.
    Gone,
    /// Entries reference it, but none whose file still matches its row: a
    /// file changed outside ByteBurrow keeps its old hash until its re-hash
    /// runs, and its new bytes must not count as this content.
    Stale,
    File {
        /// Boxed: the variant would dwarf the others.
        storage: Box<Storage>,
        path: String,
        size: u64,
        /// [`detect`]ed from the file's current bytes and name — the entry
        /// found need not be the one that queued the task.
        content_type: &'static str,
    },
}

/// Find a readable file holding `hash` — per-content work runs once per hash,
/// whichever path it lives at (ADR 0011 decision 1). Shared by core's own
/// `metadata` run and the worker assignment (`web::worker`), which hands the
/// worker the content type and size found here. Within the TIFF and ZIP
/// families the type depends on the name, so the entries holding one hash
/// may differ: the first whose type the op takes (`wanted`) is returned,
/// else the first readable one (the caller then settles the task unrun).
pub(crate) async fn locate(
    db: &DatabaseConnection,
    hash: &[u8],
    wanted: &(dyn Fn(&str) -> bool + Sync),
) -> anyhow::Result<Source> {
    let entries = entry::Entity::find()
        .filter(entry::Column::Hash.eq(hash.to_vec()))
        .order_by_asc(entry::Column::Id)
        .all(db)
        .await?;
    if entries.is_empty() {
        return Ok(Source::Gone);
    }
    let mut fallback = None;
    for entry in entries {
        let storage = Storage::find_by_id(db, entry.storage_id).await?;
        if let Ok(stat) = storage.stat_entry(&entry.path).await
            && same_stat(&entry, &stat)
        {
            // A bounded header read, not the whole file. It also surfaces
            // unreadable files (issue #6) instead of treating them as empty.
            let header = storage
                .read_file_prefix(&entry.path, SNIFF_LEN)
                .await
                .with_context(|| format!("reading file header for metadata: {}", entry.path))?;
            let content_type = detect(&entry.path, &header, stat.size);
            let found = Source::File {
                storage: Box::new(storage),
                path: entry.path,
                size: stat.size,
                content_type,
            };
            if wanted(content_type) {
                return Ok(found);
            }
            fallback.get_or_insert(found);
        }
    }
    Ok(fallback.unwrap_or(Source::Stale))
}

/// The content types core's `metadata` (EXIF) run and its worker op take.
pub(crate) fn is_image(content_type: &str) -> bool {
    content_type.starts_with("image/")
}

/// The (transient) error of a [`Source::Stale`] content: retried after the
/// re-hash.
pub(crate) fn stale(hash: &[u8]) -> anyhow::Error {
    std::io::Error::other(format!(
        "no file of content {} matches its entry (re-hash pending)",
        hex::encode(hash)
    ))
    .into()
}

/// The `metadata` task run by core itself (no worker alive): EXIF for the
/// content `hash`, stored by [`store`]. Non-images and unreferenced content
/// are a no-op; with no matching entry the task fails transiently.
pub(super) async fn extract_metadata(db: &DatabaseConnection, hash: &[u8]) -> anyhow::Result<()> {
    match locate(db, hash, &is_image).await? {
        Source::Gone => Ok(()),
        Source::Stale => Err(stale(hash)),
        Source::File {
            storage,
            path,
            content_type,
            ..
        } => {
            if !is_image(content_type) {
                return Ok(());
            }
            extract_from(db, &storage, &path, hash).await
        }
    }
}

async fn extract_from(
    db: &DatabaseConnection,
    storage: &Storage,
    path: &str,
    hash: &[u8],
) -> anyhow::Result<()> {
    info!(path, "Extracting image metadata");
    let exif = match storage.is_s3() {
        true => super::exif_remote::extract(storage, path).await?,
        false => {
            let full_path = storage.resolve_safe_path(path).await?;
            tokio::task::spawn_blocking(move || exif::extract_exif(&full_path))
                .await
                .context("EXIF extraction panicked")?
        }
    };
    store(db, hash, &exif, None).await?;
    Ok(())
}

/// Store the EXIF result for `hash` — core's own or a worker's — in one
/// transaction: under the hash lock and only while an entry still references
/// the content (a GC that dropped the last reference meanwhile would
/// otherwise leave these rows behind for good, ADR 0011 decision 6), queueing
/// reverse geocoding when it has coordinates. With `leased` (a worker's
/// result: task id, worker id) the task is completed in the same
/// transaction, fenced on the worker still holding it
/// ([`queue::complete_for_worker`]); `false` means it no longer does and
/// nothing was stored.
pub(crate) async fn store(
    db: &DatabaseConnection,
    hash: &[u8],
    exif: &ExifMetadata,
    leased: Option<(Uuid, Uuid)>,
) -> anyhow::Result<bool> {
    let txn = db.begin().await?;
    let mut geocode = false;
    if crate::storage::lock_referenced(&txn, hash).await? {
        persist_meta(&txn, hash, exif).await?;
        persist_photo(&txn, hash, exif).await?;
        if exif.latitude.is_some() && exif.longitude.is_some() {
            queue::enqueue_geocode(&txn, hash).await?;
            geocode = true;
        }
    }
    if let Some((task_id, worker_id)) = leased
        && !queue::complete_for_worker(&txn, task_id, worker_id).await?
    {
        return Ok(false);
    }
    txn.commit().await?;
    if geocode {
        queue::wake();
    }
    Ok(true)
}

/// Merge the EXIF `custom` keys into the `meta` row for `hash` (creating it
/// if needed). Existing keys not produced here — tags, keywords,
/// `face_embeddings` — are left untouched.
async fn persist_meta<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    exif: &ExifMetadata,
) -> anyhow::Result<()> {
    if exif.custom.is_empty() {
        return Ok(());
    }
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO meta (hash, tags, keywords, custom) VALUES ($1, '{}', '{}', $2) \
         ON CONFLICT (hash) DO UPDATE SET custom = meta.custom || EXCLUDED.custom",
        [
            hash.to_vec().into(),
            serde_json::Value::Object(exif.custom.clone()).into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Upsert the `photo` row (geo + date) for `hash`; the resolved place of an
/// existing row is kept.
async fn persist_photo<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    exif: &ExifMetadata,
) -> anyhow::Result<()> {
    if exif.latitude.is_none() && exif.longitude.is_none() && exif.date_unix.is_none() {
        return Ok(());
    }

    let date = exif
        .date_unix
        .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0));

    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO photo (hash, latitude, longitude, date, place) \
         VALUES ($1, $2, $3, $4, NULL) \
         ON CONFLICT (hash) DO UPDATE SET latitude = EXCLUDED.latitude, \
             longitude = EXCLUDED.longitude, date = EXCLUDED.date",
        [
            hash.to_vec().into(),
            exif.latitude.into(),
            exif.longitude.into(),
            date.into(),
        ],
    ))
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::meta;
    use crate::test_support::{runtime, test_db};
    use sea_orm::{ActiveModelTrait, Set};

    /// Regression test for issue #6: an unreadable file must surface a read
    /// error instead of being silently classified as empty data.
    #[test]
    fn unreadable_file_propagates_error() {
        runtime().block_on(async {
            let db = test_db().await;
            let result = extract_from(
                db,
                // A local storage whose root does not exist: resolving the
                // file must fail rather than yield empty metadata.
                &Storage::new(crate::entity::storage::Model {
                    id: Uuid::from_u128(1),
                    name: "unreadable".to_string(),
                    description: None,
                    path: "/nonexistent/unreadable-root".to_string(),
                    default_user: Uuid::from_u128(1),
                    default_group: Uuid::from_u128(1),
                    ignore_patterns: String::new(),
                    ..Default::default()
                }),
                "does-not-exist.jpg",
                b"unreadable-file-hash",
            )
            .await;

            assert!(
                result.is_err(),
                "unreadable file must produce an error, not empty metadata"
            );
        });
    }

    /// A worker's result completes its task in the storing transaction,
    /// even after a heartbeat renewed the lease meanwhile; once the worker
    /// no longer holds the task nothing is stored.
    #[test]
    fn a_worker_result_is_fenced_on_ownership_not_on_one_lease() {
        runtime().block_on(async {
            let db = test_db().await;
            let hash = format!("metadata-fence-{}", Uuid::new_v4()).into_bytes();
            queue::enqueue_content(db, &hash, "application/octet-stream")
                .await
                .expect("enqueue");
            let id = crate::entity::task::Entity::find()
                .filter(crate::entity::task::Column::Hash.eq(hash.clone()))
                .one(db)
                .await
                .expect("query")
                .expect("task")
                .id;
            let (w, _) = crate::auth::worker::create(db, format!("fence-{id}"), None)
                .await
                .expect("create worker");
            let (other, _) = crate::auth::worker::create(db, format!("fence-other-{id}"), None)
                .await
                .expect("create worker");
            // Claim exactly this task for `w` (the ids filter keeps other
            // suites' tasks out), then record it as `w`'s lease.
            let claimed = queue::claim(db, &[queue::KIND_METADATA], Some(&[id]), 1)
                .await
                .expect("claim");
            assert_eq!(claimed.len(), 1);
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE task SET worker_id = $2 WHERE id = $1",
                [id.into(), w.id.into()],
            ))
            .await
            .expect("assign to worker");
            // A heartbeat in flight moves the lease on.
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            assert!(queue::renew_for_worker(db, id, w.id).await.expect("renew"));

            let exif = ExifMetadata::default();
            assert!(
                !store(db, &hash, &exif, Some((id, other.id)))
                    .await
                    .expect("store"),
                "another worker's result is refused"
            );
            assert!(
                store(db, &hash, &exif, Some((id, w.id)))
                    .await
                    .expect("store"),
                "the holder's result is stored despite the renewed lease"
            );
            assert!(
                !store(db, &hash, &exif, Some((id, w.id)))
                    .await
                    .expect("store"),
                "a completed task takes no second result"
            );
            for row in [w.id, other.id] {
                crate::entity::worker::Entity::delete_by_id(row)
                    .exec(db)
                    .await
                    .expect("delete worker");
            }
        });
    }

    /// Content no entry references any more is skipped, not failed.
    #[test]
    fn unreferenced_hash_is_a_no_op() {
        runtime().block_on(async {
            let db = test_db().await;
            let hash = format!("metadata-orphan-{}", Uuid::new_v4()).into_bytes();
            extract_metadata(db, &hash).await.expect("no-op");
        });
    }

    /// EXIF keys merge into an existing `meta` row without clobbering what
    /// other producers wrote (keywords, the face contact array).
    #[test]
    fn persist_meta_merges_exif_without_clobbering_existing_keys() {
        runtime().block_on(async {
            let db = test_db().await;
            let hash = format!("metadata-merge-{}", Uuid::new_v4()).into_bytes();
            meta::ActiveModel {
                hash: Set(hash.clone()),
                tags: Set(vec![]),
                keywords: Set(vec!["beach".into()]),
                custom: Set(serde_json::json!({ "face_embeddings": [null] })),
            }
            .insert(db)
            .await
            .expect("insert meta");

            let exif = ExifMetadata {
                custom: serde_json::json!({ "exif": { "make": "Nikon" } })
                    .as_object()
                    .expect("object fixture")
                    .clone(),
                ..Default::default()
            };
            persist_meta(db, &hash, &exif).await.expect("persist meta");
            // Upsert twice: the second run must not conflict.
            persist_meta(db, &hash, &exif).await.expect("persist again");

            let stored = meta::Entity::find_by_id(hash)
                .one(db)
                .await
                .expect("query meta")
                .expect("meta row");
            assert_eq!(stored.keywords, vec!["beach".to_string()]);
            assert_eq!(stored.custom["face_embeddings"], serde_json::json!([null]));
            assert_eq!(stored.custom["exif"]["make"], serde_json::json!("Nikon"));
        });
    }
}
