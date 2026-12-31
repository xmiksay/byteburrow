//! `thumbnails` (#119): decode a common image (JPEG, PNG, WebP, GIF — its
//! first frame —, TIFF, BMP), apply its EXIF orientation and encode every
//! [`THUMBNAIL_SIZES`] rendition as lossy WebP: the long edge at most the
//! size's, aspect kept, never upscaled. Runs on the op's blocking thread.
//! For audio content (#99) the picture rendered is its embedded cover art;
//! an audio file without one completes with no thumbnails. An SVG (#124,
//! `svg`) is rasterised, sandboxed, at the largest size first.
//!
//! The op announces what it renders ([`RENDERED_TYPES`]) in the hello; core
//! queues and assigns `thumbnails` only for announced types.
//!
//! Content that does not decode as an image (an image signature over
//! corrupt or truncated data, `storage::detect`) completes with no thumbnails
//! ([`TaskResult::Thumbnails`] `none`), not as a failure; an image over the
//! pixel/allocation limit still fails permanently, so `task.last_error`
//! says why a real image has no thumbnail.

use std::io::Cursor;

use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

use super::{CoreData, MAX_FULL_BYTES, Op, OpError, Output};
use crate::api::{
    Assignment, KIND_THUMBNAILS, MAX_THUMBNAIL_BYTES, RASTER_TYPES, THUMBNAIL_SIZES, TaskResult,
    has_cover_art, is_webp,
};

mod svg;

/// The largest thumbnail's long edge: an SVG is drawn at this size (const:
/// evaluated at compile time).
const LARGEST_EDGE: u32 = THUMBNAIL_SIZES[THUMBNAIL_SIZES.len() - 1].1;

/// The content types the op renders, announced in the hello: the raster
/// formats it decodes, SVG, and audio (its cover art).
pub const RENDERED_TYPES: [&str; 8] = [
    RASTER_TYPES[0],
    RASTER_TYPES[1],
    RASTER_TYPES[2],
    RASTER_TYPES[3],
    RASTER_TYPES[4],
    RASTER_TYPES[5],
    svg::SVG_TYPE,
    "audio/*",
];

/// The op's knobs (`BYTEBURROW_WORKER__THUMBNAIL_*`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThumbnailSettings {
    /// Largest image decoded, in pixels (width × height).
    pub max_pixels: u64,
    /// WebP quality, 1–100.
    pub quality: f32,
}

impl Default for ThumbnailSettings {
    fn default() -> Self {
        Self {
            max_pixels: 100_000_000,
            quality: 80.0,
        }
    }
}

/// The `thumbnails` op.
pub struct Thumbnails(pub ThumbnailSettings);

impl Op for Thumbnails {
    fn kind(&self) -> &'static str {
        KIND_THUMBNAILS
    }

    fn content_types(&self) -> &'static [&'static str] {
        &RENDERED_TYPES
    }

    fn run(&self, task: &Assignment, core: &dyn CoreData) -> Result<Output, OpError> {
        if has_cover_art(&task.content_type) {
            // An audio file's embedded cover art (#99), read by ranges.
            let cover = super::audio_meta::read_with(task, core, crate::media::cover)?;
            let _span = tracing::info_span!("cover_art", task_id = %task.task_id).entered();
            return Ok(match cover.map(|c| render(&c, &self.0)).transpose()? {
                Some(Some(parts)) => Output::Thumbnails(parts),
                _ => Output::Json(TaskResult::Thumbnails { none: true }),
            });
        }
        let is_svg = task.content_type == svg::SVG_TYPE;
        let max = if is_svg {
            svg::MAX_SVG_BYTES
        } else {
            MAX_FULL_BYTES
        };
        if task.size > max {
            return Err(OpError::permanent(format!(
                "the image ({} bytes) is over the worker's {} MiB read limit",
                task.size,
                max / (1024 * 1024)
            )));
        }
        let data = core.content(task.task_id, None, max)?;
        let _span = tracing::info_span!("thumbnails", task_id = %task.task_id).entered();
        let parts = if is_svg {
            svg::rasterize(data, LARGEST_EDGE)?
                .map(|image| renditions(image, &self.0))
                .transpose()?
        } else {
            render(&data, &self.0)?
        };
        Ok(match parts {
            Some(parts) => Output::Thumbnails(parts),
            None => Output::Json(TaskResult::Thumbnails { none: true }),
        })
    }
}

/// WebP renditions by size name.
pub(crate) type Renditions = Vec<(&'static str, Vec<u8>)>;

/// Every rendition of the image `data`, largest first; `None` when `data`
/// does not decode as an image.
pub(crate) fn render(
    data: &[u8],
    settings: &ThumbnailSettings,
) -> Result<Option<Renditions>, OpError> {
    let Some(image) = decode(data, settings.max_pixels)? else {
        return Ok(None);
    };
    renditions(image, settings).map(Some)
}

/// Every rendition of `image`, largest first.
fn renditions(
    mut image: DynamicImage,
    settings: &ThumbnailSettings,
) -> Result<Renditions, OpError> {
    let mut out = Vec::with_capacity(THUMBNAIL_SIZES.len());
    // Each size from the previous, larger one: the big downscale runs once.
    for (name, edge) in THUMBNAIL_SIZES.iter().rev() {
        let (w, h) = fit((image.width(), image.height()), *edge);
        if (w, h) != (image.width(), image.height()) {
            image = image.thumbnail_exact(w, h);
        }
        let webp = encode(&image, settings.quality)?;
        if webp.len() > MAX_THUMBNAIL_BYTES {
            return Err(OpError::permanent(format!(
                "the {name} thumbnail is over core's {MAX_THUMBNAIL_BYTES}-byte limit"
            )));
        }
        out.push((*name, webp));
    }
    Ok(out)
}

/// Decode `data` oriented upright, refusing images over `max_pixels`
/// before their pixels are allocated; `None` when it does not decode. A
/// limit refusal is a permanent failure: the same bytes will not fit on a
/// retry.
pub(crate) fn decode(data: &[u8], max_pixels: u64) -> Result<Option<DynamicImage>, OpError> {
    match decode_image(data, max_pixels) {
        Ok(image) => Ok(Some(image)),
        Err(None) => Ok(None),
        Err(Some(limit)) => Err(limit),
    }
}

/// [`decode`] with "not an image" as `Err(None)`.
fn decode_image(data: &[u8], max_pixels: u64) -> Result<DynamicImage, Option<OpError>> {
    let bad = |e: image::ImageError| match e {
        image::ImageError::Limits(e) => Some(OpError::permanent(format!(
            "the image is over the worker's decoding limit: {e}"
        ))),
        // Logged so a corrupt real image can be told from a non-image.
        e => {
            tracing::info!(error = %e, "the content does not decode, no thumbnails");
            None
        }
    };
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|_| None)?;
    let mut limits = Limits::default();
    // Room for the widest pixel type (16-bit RGBA) of an allowed image.
    limits.max_alloc = Some(max_pixels.saturating_mul(8));
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(bad)?;
    let (w, h) = decoder.dimensions();
    let pixels = u64::from(w) * u64::from(h);
    if pixels > max_pixels {
        return Err(Some(OpError::permanent(format!(
            "the image ({w}×{h}) is over the worker's {max_pixels}-pixel limit"
        ))));
    }
    let orientation = decoder.orientation().map_err(bad)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(bad)?;
    image.apply_orientation(orientation);
    Ok(image)
}

/// `(w, h)` scaled so its long edge is at most `edge`, aspect kept (each
/// side at least 1 px); a smaller image keeps its size.
pub(crate) fn fit((w, h): (u32, u32), edge: u32) -> (u32, u32) {
    let long = w.max(h);
    if long <= edge {
        return (w, h);
    }
    let scale = |side: u32| {
        let scaled = (u64::from(side) * u64::from(edge) + u64::from(long) / 2) / u64::from(long);
        u32::try_from(scaled.max(1)).unwrap_or(edge)
    };
    if w >= h {
        (edge, scale(h))
    } else {
        (scale(w), edge)
    }
}

/// Lossy WebP of `image` (alpha kept when it has any).
fn encode(image: &DynamicImage, quality: f32) -> Result<Vec<u8>, OpError> {
    let (w, h) = (image.width(), image.height());
    let encoded = if image.color().has_alpha() {
        let rgba = image.to_rgba8();
        webp::Encoder::from_rgba(&rgba, w, h).encode_simple(false, quality)
    } else {
        let rgb = image.to_rgb8();
        webp::Encoder::from_rgb(&rgb, w, h).encode_simple(false, quality)
    }
    .map_err(|e| OpError::permanent(format!("WebP encoding failed: {e:?}")))?;
    debug_assert!(is_webp(&encoded));
    Ok(encoded.to_vec())
}

#[cfg(test)]
mod tests;
