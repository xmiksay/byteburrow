//! The `audio_meta` task (#99, ADR 0010): an audio
//! file's tags or a video file's container probe, stored in the `audio` and
//! `video` tables. A worker runs it; core's runner runs it itself
//! ([`run`]) only while no worker serving it was seen within
//! `WORKER_GRACE_SECS`, with the same extraction (`byteburrow_worker::media`).
//!
//! [`backfill`] queues it for the audio and video stored before it existed,
//! and `thumbnails` (the embedded cover art) for the audio among them.

use std::io;
use std::ops::Range;

use anyhow::Context;
use byteburrow_worker::api::{AudioMetaResult, PLAYLIST_TYPES, is_media, is_playlist};
use byteburrow_worker::media::{self, RangeReader};
use futures_util::TryStreamExt;
use sea_orm::sea_query::OnConflict;
use sea_orm::{DatabaseConnection, DatabaseTransaction, EntityTrait, Set, TransactionTrait};
use uuid::Uuid;

use super::metadata::{Source, locate, stale};
use super::queue;
use crate::entity::{audio, video};
use crate::storage::Storage;

/// The content types the backfill queues `audio_meta` for (`is_media`:
/// these, playlists excepted).
const MEDIA_PATTERNS: [&str; 2] = ["audio/%", "video/%"];

/// Queue `audio_meta` for every referenced audio or video hash that has
/// none, and `thumbnails` (cover art) for every audio hash of a type the
/// workers announced (`thumbnail_types`) that has none — audio stored before
/// #99 never got either; returns how many hashes were visited.
pub async fn backfill(db: &DatabaseConnection) -> anyhow::Result<usize> {
    use super::backfill::enqueue_missing;
    let meta = enqueue_missing(db, queue::KIND_AUDIO_META, &MEDIA_PATTERNS, &PLAYLIST_TYPES);
    let meta = meta.await?;
    let covers = cover_art_patterns(&super::thumbnail_types::effective(db).await?);
    if covers.is_empty() {
        return Ok(meta);
    }
    let covers: Vec<&str> = covers.iter().map(String::as_str).collect();
    let covers = enqueue_missing(db, queue::KIND_THUMBNAILS, &covers, &PLAYLIST_TYPES);
    Ok(meta + covers.await?)
}

/// The SQL `LIKE` patterns of the audio types whose cover art the
/// `thumbnails` patterns `effective` cover: the family wildcard `audio/*`
/// (`audio/%`, playlists excluded by the caller) or an exact audio type —
/// never a playlist type. Every other pattern is no audio.
fn cover_art_patterns(effective: &[String]) -> Vec<String> {
    effective
        .iter()
        .filter(|p| match p.strip_prefix("audio/") {
            Some(sub) => sub == "*" || !is_playlist(p),
            None => false,
        })
        .map(|p| super::thumbnail_types::like_pattern(p))
        .collect()
}

/// Core's own run (no worker alive): the content `hash` is located, probed
/// on a blocking thread — a local file or an S3 object, both by ranged
/// reads under one budget — and stored. Unreferenced content and other types are a no-op;
/// with no matching entry the task fails transiently.
pub(super) async fn run(db: &DatabaseConnection, hash: &[u8]) -> anyhow::Result<()> {
    let (storage, path, size, content_type) = match locate(db, hash, &is_media).await? {
        Source::Gone => return Ok(()),
        Source::Stale => return Err(stale(hash)),
        Source::File {
            storage,
            path,
            size,
            content_type,
        } => (storage, path, size, content_type),
    };
    if !is_media(content_type) {
        return Ok(());
    }
    tracing::info!(path, "Extracting audio/video metadata");
    let result = if storage.is_s3() {
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            // The runner's thread drives the runtime while it awaits this
            // blocking task, so `block_on` from here completes.
            let fetch = |r: Range<u64>| handle.block_on(read(&storage, &path, r));
            media::probe(RangeReader::new(size, fetch), content_type)
        })
        .await
        .context("media probe panicked")?
    } else {
        let full_path = storage.resolve_safe_path(&path).await?;
        tokio::task::spawn_blocking(move || {
            let file = std::fs::File::open(full_path)?;
            let size = file.metadata()?.len();
            let reader = RangeReader::new(size, read_at(file));
            Ok::<_, io::Error>(media::probe(reader, content_type))
        })
        .await
        .context("media probe panicked")??
    };
    store(db, hash, &result, None).await?;
    Ok(())
}

/// The ranges of a local file, for a [`RangeReader`]: core reads a local
/// file like a worker's or an S3 storage's content, so the same read
/// budget bounds what a crafted file can make the probe read.
fn read_at(file: std::fs::File) -> impl FnMut(Range<u64>) -> io::Result<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    move |r: Range<u64>| {
        let len = usize::try_from(r.end - r.start).map_err(io::Error::other)?;
        let mut buf = vec![0; len];
        file.read_exact_at(&mut buf, r.start)?;
        Ok(buf)
    }
}

/// The bytes `range` of `path` (an S3 object).
async fn read(storage: &Storage, path: &str, range: Range<u64>) -> io::Result<Vec<u8>> {
    let chunks: Vec<bytes::Bytes> = storage.read_range(path, range).await?.try_collect().await?;
    Ok(chunks.concat())
}

/// Store `result` for `hash` — core's or a worker's — in one transaction,
/// under the hash lock and only while an entry still references the
/// content (like [`super::metadata::store`]). With `leased` (task id, worker
/// id) the task is completed in the same transaction, fenced on the worker
/// still holding it; `false` when it no longer does and nothing was stored.
pub(crate) async fn store(
    db: &DatabaseConnection,
    hash: &[u8],
    result: &AudioMetaResult,
    leased: Option<(Uuid, Uuid)>,
) -> anyhow::Result<bool> {
    let txn = db.begin().await?;
    if crate::storage::lock_referenced(&txn, hash).await? {
        persist(&txn, hash, result).await?;
    }
    if let Some((task_id, worker_id)) = leased
        && !queue::complete_for_worker(&txn, task_id, worker_id).await?
    {
        return Ok(false);
    }
    txn.commit().await?;
    Ok(true)
}

fn int(n: Option<u32>) -> Option<i32> {
    n.and_then(|n| i32::try_from(n).ok())
}

fn long(n: Option<u64>) -> Option<i64> {
    n.and_then(|n| i64::try_from(n).ok())
}

async fn persist(
    txn: &DatabaseTransaction,
    hash: &[u8],
    result: &AudioMetaResult,
) -> anyhow::Result<()> {
    if let Some(a) = &result.audio {
        let row = audio::ActiveModel {
            hash: Set(hash.to_vec()),
            title: Set(a.title.clone()),
            artist: Set(a.artist.clone()),
            album: Set(a.album.clone()),
            album_artist: Set(a.album_artist.clone()),
            track: Set(int(a.track)),
            disc: Set(int(a.disc)),
            genre: Set(a.genre.clone()),
            year: Set(a.year),
            duration_ms: Set(long(a.duration_ms)),
            has_cover: Set(a.has_cover),
        };
        use audio::Column as C;
        let on_conflict = OnConflict::column(C::Hash)
            .update_columns([
                C::Title,
                C::Artist,
                C::Album,
                C::AlbumArtist,
                C::Track,
                C::Disc,
                C::Genre,
                C::Year,
                C::DurationMs,
                C::HasCover,
            ])
            .to_owned();
        audio::Entity::insert(row)
            .on_conflict(on_conflict)
            .exec_without_returning(txn)
            .await?;
    }
    if let Some(v) = &result.video {
        let row = video::ActiveModel {
            hash: Set(hash.to_vec()),
            container: Set(v.container.clone()),
            duration_ms: Set(long(v.duration_ms)),
            width: Set(int(v.width)),
            height: Set(int(v.height)),
            recorded_at: Set(v
                .recorded_at
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0))),
        };
        use video::Column as C;
        let on_conflict = OnConflict::column(C::Hash)
            .update_columns([
                C::Container,
                C::DurationMs,
                C::Width,
                C::Height,
                C::RecordedAt,
            ])
            .to_owned();
        video::Entity::insert(row)
            .on_conflict(on_conflict)
            .exec_without_returning(txn)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
