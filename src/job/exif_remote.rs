//! EXIF of a file in an S3 storage, read by core when no worker runs
//! `metadata` (ADR 0021): no local path, so the bytes are fetched — the
//! head first, like the worker does.

use anyhow::Context;
use byteburrow_worker::exif::{self, ExifMetadata};

use crate::storage::Storage;

/// Head of an S3 image read for EXIF, as the worker does: enough for
/// JPEG/PNG/WebP, whose EXIF comes first.
const REMOTE_HEAD: u64 = 256 * 1024;
/// Largest S3 image read whole when the head holds no EXIF (TIFF-based
/// containers may keep it anywhere); a larger one gets no EXIF from core —
/// a worker reads up to 256 MiB.
const REMOTE_FULL: u64 = 32 * 1024 * 1024;

/// EXIF of an S3 file (no local path): the head first, then — up to
/// [`REMOTE_FULL`] — the whole file, parsed in memory.
pub(super) async fn extract(storage: &Storage, path: &str) -> anyhow::Result<ExifMetadata> {
    use std::io::Cursor;
    let size = storage.stat_entry(path).await?.size;
    let head = storage.read_file_prefix(path, REMOTE_HEAD).await?;
    let parse = |bytes: Vec<u8>| {
        tokio::task::spawn_blocking(move || exif::try_extract(&mut Cursor::new(bytes)).ok())
    };
    if let Some(found) = parse(head).await.context("EXIF extraction panicked")? {
        return Ok(found);
    }
    if size <= REMOTE_HEAD {
        return Ok(ExifMetadata::default());
    }
    if size > REMOTE_FULL {
        tracing::warn!(
            path,
            size,
            "no EXIF in the head of a large S3 image; skipped"
        );
        return Ok(ExifMetadata::default());
    }
    let full = storage.read_file_prefix(path, REMOTE_FULL).await?;
    Ok(parse(full)
        .await
        .context("EXIF extraction panicked")?
        .unwrap_or_default())
}
