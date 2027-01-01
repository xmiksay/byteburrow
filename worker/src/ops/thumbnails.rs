//! `thumbnails` (#119): decode a common image (JPEG, PNG, WebP, GIF — its
//! first frame —, TIFF, BMP), apply its EXIF orientation and encode every
//! [`THUMBNAIL_SIZES`] rendition as lossy WebP: the long edge at most the
//! size's, aspect kept, never upscaled. Runs on the op's blocking thread.
//! For audio content (#99) the picture rendered is its embedded cover art;
//! an audio file without one completes with no thumbnails. An STL mesh
//! (#124) is drawn by the op's own bounded rasteriser ([`stl`]) at the
//! largest size, then scaled like an image.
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

mod stl;

use stl::{STL_LIMITS, STL_TYPE};

/// The content types the op renders, announced in the hello: the raster
/// formats it decodes, audio (its cover art) and STL meshes. SVG is not
/// rendered (#155): it shows its type icon.
pub const RENDERED_TYPES: [&str; 8] = [
    RASTER_TYPES[0],
    RASTER_TYPES[1],
    RASTER_TYPES[2],
    RASTER_TYPES[3],
    RASTER_TYPES[4],
    RASTER_TYPES[5],
    "audio/*",
    STL_TYPE,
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
        if task.content_type == STL_TYPE {
            return render_stl(task, core, self.0.quality);
        }
        if task.size > MAX_FULL_BYTES {
            return Err(OpError::permanent(format!(
                "the image ({} bytes) is over the worker's {} MiB read limit",
                task.size,
                MAX_FULL_BYTES / (1024 * 1024)
            )));
        }
        let data = core.content(task.task_id, None, MAX_FULL_BYTES)?;
        let _span = tracing::info_span!("thumbnails", task_id = %task.task_id).entered();
        Ok(match render(&data, &self.0)? {
            Some(parts) => Output::Thumbnails(parts),
            None => Output::Json(TaskResult::Thumbnails { none: true }),
        })
    }
}

/// The long edge of the largest size ([`THUMBNAIL_SIZES`] ascend).
const LARGEST_EDGE: u32 = THUMBNAIL_SIZES[THUMBNAIL_SIZES.len() - 1].1;

/// An STL mesh drawn at the largest size, then scaled to every size.
fn render_stl(task: &Assignment, core: &dyn CoreData, quality: f32) -> Result<Output, OpError> {
    if task.size > STL_LIMITS.max_bytes {
        return Err(stl::too_big(task.size, &STL_LIMITS));
    }
    let data = core.content(task.task_id, None, STL_LIMITS.max_bytes)?;
    let _span = tracing::info_span!("stl", task_id = %task.task_id).entered();
    let mesh = stl::load(&data, &STL_LIMITS)?;
    // The content (up to 64 MiB) is not needed past parsing.
    drop(data);
    let canvas = match mesh {
        Some(mesh) => stl::draw_mesh(&mesh, LARGEST_EDGE, &STL_LIMITS)?,
        None => None,
    };
    Ok(match canvas {
        Some(canvas) => Output::Thumbnails(renditions(DynamicImage::ImageRgba8(canvas), quality)?),
        None => {
            tracing::info!("the content is no drawable STL mesh, no thumbnails");
            Output::Json(TaskResult::Thumbnails { none: true })
        }
    })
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
    renditions(image, settings.quality).map(Some)
}

/// Every rendition of `image`, largest first.
fn renditions(mut image: DynamicImage, quality: f32) -> Result<Renditions, OpError> {
    let mut out = Vec::with_capacity(THUMBNAIL_SIZES.len());
    // Each size from the previous, larger one: the big downscale runs once.
    for (name, edge) in THUMBNAIL_SIZES.iter().rev() {
        let (w, h) = fit((image.width(), image.height()), *edge);
        if (w, h) != (image.width(), image.height()) {
            image = image.thumbnail_exact(w, h);
        }
        let webp = encode(&image, quality)?;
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
