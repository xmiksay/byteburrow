use std::path::Path;

use anyhow::Context;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
use tracing::info;

use crate::entity::{entry, meta, photo};
use crate::storage::{Storage, determine_content_type};

use super::exif::{self, ExifMetadata};

/// Extract host-native metadata (EXIF, then reverse geocoding) for an image
/// and persist it to `meta.custom` / `photo`. Non-images are a no-op.
/// Sole caller: `JobRunner::process_file`.
///
/// ML classification (faces, keywords, colours) and thumbnails left core in
/// #88; they return with the processing worker (ADR 0010).
pub(super) async fn extract_metadata(
    db: &DatabaseConnection,
    storage: &Storage,
    entry: &entry::Model,
    hash_bytes: &[u8],
) -> anyhow::Result<()> {
    // Determine MIME from a bounded header read instead of slurping the whole
    // file. The header read also surfaces unreadable/missing files early
    // (issue #6) instead of silently treating them as empty.
    let header = storage
        .read_file_prefix(&entry.path, MIME_HEADER_LEN)
        .await
        .with_context(|| format!("reading file header for metadata: {}", entry.path))?;
    // Extension lookup works off the relative path; magic bytes off `header`.
    // A wrong extension with image magic bytes still qualifies.
    let mime_type = determine_content_type(Path::new(&entry.path), &header);
    if !mime_type.starts_with("image/") {
        return Ok(());
    }
    info!(
        path = &entry.path,
        mime = mime_type,
        "Extracting image metadata"
    );

    let exif = exif::extract_exif(&storage.get_full_path(&entry.path));
    persist_meta(db, hash_bytes, &exif).await?;
    persist_photo(db, hash_bytes, &exif).await?;

    // Resolve the photo's EXIF coordinates into a place name (#2). Best
    // effort: a provider outage must never fail the job.
    let config = crate::config::Config::get();
    if let Err(e) = crate::geo::resolve_photo_place(db, hash_bytes, &config).await {
        tracing::warn!(error = %e, "photo location resolution skipped");
    }

    Ok(())
}

/// Magic-byte signatures need at most the first 12 bytes; read a little more
/// for headroom. Bounded so we never load large media just to sniff its type.
const MIME_HEADER_LEN: u64 = 64;

/// Merge the EXIF `custom` keys into the `meta` row for `hash_bytes`
/// (creating it if needed). Existing keys not produced here — tags,
/// keywords, `face_embeddings` — are left untouched.
async fn persist_meta(
    db: &DatabaseConnection,
    hash_bytes: &[u8],
    exif: &ExifMetadata,
) -> anyhow::Result<()> {
    if exif.custom.is_empty() {
        return Ok(());
    }

    let existing = meta::Entity::find_by_id(hash_bytes.to_vec())
        .one(db)
        .await?;

    match existing {
        Some(m) => {
            let mut custom = match m.custom {
                serde_json::Value::Object(map) => map,
                _ => serde_json::Map::new(),
            };
            custom.extend(exif.custom.clone());
            let active = meta::ActiveModel {
                hash: Set(hash_bytes.to_vec()),
                custom: Set(serde_json::Value::Object(custom)),
                ..Default::default()
            };
            active.update(db).await?;
        }
        None => {
            let active = meta::ActiveModel {
                hash: Set(hash_bytes.to_vec()),
                tags: Set(vec![]),
                keywords: Set(vec![]),
                custom: Set(serde_json::Value::Object(exif.custom.clone())),
            };
            active.insert(db).await?;
        }
    }

    Ok(())
}

/// Upsert the `photo` row (geo + date) for `hash_bytes`.
async fn persist_photo(
    db: &DatabaseConnection,
    hash_bytes: &[u8],
    exif: &ExifMetadata,
) -> anyhow::Result<()> {
    if exif.latitude.is_none() && exif.longitude.is_none() && exif.date_unix.is_none() {
        return Ok(());
    }

    let date = exif
        .date_unix
        .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0).map(|dt| dt.naive_utc()));

    let existing = photo::Entity::find_by_id(hash_bytes.to_vec())
        .one(db)
        .await?;

    match existing {
        Some(_) => {
            let active = photo::ActiveModel {
                hash: Set(hash_bytes.to_vec()),
                latitude: Set(exif.latitude),
                longitude: Set(exif.longitude),
                date: Set(date),
                ..Default::default()
            };
            active.update(db).await?;
        }
        None => {
            let active = photo::ActiveModel {
                hash: Set(hash_bytes.to_vec()),
                latitude: Set(exif.latitude),
                longitude: Set(exif.longitude),
                date: Set(date),
                keywords: Set(vec![]),
                // Resolved afterwards by geo::resolve_photo_place (#2).
                place: Set(None),
            };
            active.insert(db).await?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{runtime, test_db};

    /// Regression test for issue #6: an unreadable file must surface a read
    /// error instead of being silently classified as empty data.
    #[test]
    fn unreadable_file_propagates_error() {
        runtime().block_on(async {
            let db = test_db().await;
            let epoch = chrono::DateTime::from_timestamp(0, 0)
                .expect("epoch timestamp")
                .naive_utc();
            let entry = entry::Model {
                id: 1,
                storage_id: 1,
                user_id: 1,
                group_id: 1,
                parent_id: None,
                path: "does-not-exist.jpg".to_string(),
                hash: None,
                entry_type: entry::EntryType::File,
                notify: false,
                skip_plugins: false,
                size: 0,
                modified_at: epoch,
                created_at: epoch,
            };

            let result = extract_metadata(
                db,
                // A local storage whose root does not exist: the bounded
                // header read must fail rather than treat it as empty.
                &Storage::new(crate::entity::storage::Model {
                    id: 1,
                    name: "unreadable".to_string(),
                    description: None,
                    path: "/nonexistent/unreadable-root".to_string(),
                    default_user: 1,
                    default_group: 1,
                    ignore_patterns: String::new(),
                }),
                &entry,
                b"unreadable-file-hash",
            )
            .await;

            assert!(
                result.is_err(),
                "unreadable file must produce an error, not empty metadata"
            );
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
