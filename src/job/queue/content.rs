//! Queueing the per-content processing when an entry starts referencing a
//! hash (a write) or its type is re-detected (a rename).

use byteburrow_worker::api::{is_media, is_raster_image};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement};
use serde_json::json;

use super::{
    KIND_ANALYZE, KIND_AUDIO_META, KIND_METADATA, KIND_THUMBNAILS, LOCK_HASH, OnExisting, enqueue,
    enqueue_faces, lock_hash,
};
use crate::job::thumbnail_types;

/// Queue the per-content processing for `hash`, of the detected
/// `content_type` (`storage::detect`), unless it already ran (or is
/// queued/running); a `failed` one is re-armed. `metadata` always (its run
/// skips non-images), the rest by type ([`enqueue_thumbnails`]). Call it in
/// the transaction that makes an entry reference `hash`: the hash lock
/// orders it against a concurrent garbage collection of the same content.
///
/// The hash lock and the workers' announced thumbnail types are one
/// statement, so a write pays no extra round trip for the types.
pub async fn enqueue_content<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    content_type: &str,
) -> Result<(), DbErr> {
    #[derive(FromQueryResult)]
    struct Announced {
        types: Vec<String>,
    }
    let announced = Announced::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "WITH locked AS (SELECT {LOCK_HASH}) SELECT ({}) AS types FROM locked",
            thumbnail_types::announced_sql()
        ),
        [hash.to_vec().into()],
    ))
    .one(db)
    .await?
    .map(|a| a.types)
    .unwrap_or_default();
    let on_existing = OnExisting::RearmFailed;
    enqueue(db, hash, KIND_METADATA, json!({}), "", on_existing).await?;
    let effective = thumbnail_types::or_default(announced);
    enqueue_typed(db, hash, content_type, on_existing, &effective).await?;
    Ok(())
}

/// Queue the per-type work for `hash` of the detected `content_type`:
/// `audio_meta` for audio and video ([`is_media`]); `thumbnails` when the
/// workers announced the type (`job::thumbnail_types`, #124 — audio: its
/// cover art); `analyze` and `faces` for every queued embedding model
/// (`face::queued_models`) when it is a raster image the worker decodes
/// ([`is_raster_image`]). `true` when `thumbnails` were queued. Like
/// [`enqueue_content`], call it in the transaction that references `hash`
/// — also when a rename re-detects the type of existing content.
pub async fn enqueue_thumbnails<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    content_type: &str,
    on_existing: OnExisting,
) -> Result<bool, DbErr> {
    let effective = thumbnail_types::effective(db).await?;
    enqueue_typed(db, hash, content_type, on_existing, &effective).await
}

/// [`enqueue_thumbnails`] with the effective thumbnail types at hand.
async fn enqueue_typed<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    content_type: &str,
    on_existing: OnExisting,
    effective: &[String],
) -> Result<bool, DbErr> {
    let media = is_media(content_type);
    let raster = is_raster_image(content_type);
    let thumbnails = thumbnail_types::covers(effective, content_type);
    if !(media || raster || thumbnails) {
        return Ok(false);
    }
    lock_hash(db, hash).await?;
    if media {
        enqueue(db, hash, KIND_AUDIO_META, json!({}), "", on_existing).await?;
    }
    if thumbnails {
        enqueue(db, hash, KIND_THUMBNAILS, json!({}), "", on_existing).await?;
    }
    if raster {
        enqueue(db, hash, KIND_ANALYZE, json!({}), "", on_existing).await?;
        for model in crate::face::queued_models() {
            enqueue_faces(db, hash, model, on_existing).await?;
        }
    }
    Ok(thumbnails)
}
