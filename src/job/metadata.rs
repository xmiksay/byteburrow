use std::path::Path;

use anyhow::Context;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    QueryOrder, Statement, TransactionTrait,
};
use tracing::info;

use crate::entity::entry;
use crate::storage::{Storage, determine_content_type, same_stat};

use super::exif::{self, ExifMetadata};

/// The `metadata` task: extract host-native metadata (EXIF, then reverse
/// geocoding) for the content `hash` and persist it to `meta.custom` /
/// `photo`. Non-images are a no-op, and so is content no entry references
/// any more (it was garbage-collected meanwhile).
///
/// The content is read through an entry holding the hash — per-content work
/// runs once per hash, whichever path it lives at (ADR 0011 decision 1) —
/// but only one whose file still matches the row's stat: a file changed
/// outside ByteBurrow keeps its old hash until its re-hash runs, and its new
/// bytes must not be stored as this content's metadata. With no matching
/// entry the task fails transiently and retries after the re-hash.
pub(super) async fn extract_metadata(db: &DatabaseConnection, hash: &[u8]) -> anyhow::Result<()> {
    let entries = entry::Entity::find()
        .filter(entry::Column::Hash.eq(hash.to_vec()))
        .order_by_asc(entry::Column::Id)
        .all(db)
        .await?;
    if entries.is_empty() {
        return Ok(());
    }
    for entry in entries {
        let storage = Storage::find_by_id(db, entry.storage_id).await?;
        if let Ok(stat) = storage.stat_entry(&entry.path).await
            && same_stat(&entry, &stat)
        {
            return extract_from(db, &storage, &entry.path, hash).await;
        }
    }
    Err(std::io::Error::other(format!(
        "no file of content {} matches its entry (re-hash pending)",
        hex::encode(hash)
    ))
    .into())
}

async fn extract_from(
    db: &DatabaseConnection,
    storage: &Storage,
    path: &str,
    hash: &[u8],
) -> anyhow::Result<()> {
    // Determine MIME from a bounded header read instead of slurping the whole
    // file. The header read also surfaces unreadable/missing files early
    // (issue #6) instead of silently treating them as empty.
    let header = storage
        .read_file_prefix(path, MIME_HEADER_LEN)
        .await
        .with_context(|| format!("reading file header for metadata: {path}"))?;
    // Extension lookup works off the relative path; magic bytes off `header`.
    // A wrong extension with image magic bytes still qualifies.
    let mime_type = determine_content_type(Path::new(path), &header);
    if !mime_type.starts_with("image/") {
        return Ok(());
    }
    info!(path, mime = mime_type, "Extracting image metadata");

    let full_path = storage.resolve_safe_path(path).await?;
    let exif = tokio::task::spawn_blocking(move || exif::extract_exif(&full_path))
        .await
        .context("EXIF extraction panicked")?;
    // Written under the hash lock, and only while an entry still references
    // the content: a GC that dropped the last reference meanwhile would
    // otherwise leave these rows behind for good (ADR 0011 decision 6).
    let txn = db.begin().await?;
    if !crate::storage::lock_referenced(&txn, hash).await? {
        return Ok(());
    }
    persist_meta(&txn, hash, &exif).await?;
    persist_photo(&txn, hash, &exif).await?;
    txn.commit().await?;

    // Resolve the photo's EXIF coordinates into a place name (#2). Best
    // effort: a provider outage must never fail the task.
    let config = crate::config::Config::get();
    if let Err(e) = crate::geo::resolve_photo_place(db, hash, &config).await {
        tracing::warn!(error = %e, "photo location resolution skipped");
    }

    Ok(())
}

/// Magic-byte signatures need at most the first 12 bytes; read a little more
/// for headroom. Bounded so we never load large media just to sniff its type.
const MIME_HEADER_LEN: u64 = 64;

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

/// Upsert the `photo` row (geo + date) for `hash`; keywords and the resolved
/// place of an existing row are kept.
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
        "INSERT INTO photo (hash, latitude, longitude, date, keywords, place) \
         VALUES ($1, $2, $3, $4, '{}', NULL) \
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
    use uuid::Uuid;

    /// Regression test for issue #6: an unreadable file must surface a read
    /// error instead of being silently classified as empty data.
    #[test]
    fn unreadable_file_propagates_error() {
        runtime().block_on(async {
            let db = test_db().await;
            let result = extract_from(
                db,
                // A local storage whose root does not exist: the bounded
                // header read must fail rather than treat it as empty.
                &Storage::new(crate::entity::storage::Model {
                    id: Uuid::from_u128(1),
                    name: "unreadable".to_string(),
                    description: None,
                    path: "/nonexistent/unreadable-root".to_string(),
                    default_user: Uuid::from_u128(1),
                    default_group: Uuid::from_u128(1),
                    ignore_patterns: String::new(),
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

    /// Content no entry references any more is skipped, not failed.
    #[test]
    fn unreferenced_hash_is_a_no_op() {
        runtime().block_on(async {
            let db = test_db().await;
            let hash = format!("metadata-orphan-{}", uuid::Uuid::new_v4()).into_bytes();
            extract_metadata(db, &hash).await.expect("no-op");
        });
    }

    /// EXIF keys merge into an existing `meta` row without clobbering what
    /// other producers wrote (keywords, the face contact array).
    #[test]
    fn persist_meta_merges_exif_without_clobbering_existing_keys() {
        runtime().block_on(async {
            let db = test_db().await;
            let hash = format!("metadata-merge-{}", uuid::Uuid::new_v4()).into_bytes();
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
