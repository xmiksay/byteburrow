//! `analyze` (#121): an image's dominant colours ([`colors`]) and, when the
//! worker has an LLM ([`crate::llm`]), its keywords. The colours are CPU
//! work on the op's blocking thread; the LLM call is the op's wait step
//! ([`Staged::Wait`]), run after the CPU permit is released.
//!
//! Content that does not decode completes with an empty result (the
//! thumbnails rule); an image over the pixel limit fails permanently. Any
//! LLM failure only drops the keywords: the colours are still stored and
//! the task completes.

use std::io::Cursor;
use std::sync::Arc;

use image::DynamicImage;
use image::codecs::jpeg::JpegEncoder;

use super::thumbnails::{decode, fit};
use super::{CoreData, MAX_FULL_BYTES, Op, OpError, Output, Staged};
use crate::api::{AnalyzeResult, Assignment, KIND_ANALYZE, TaskResult};
use crate::llm::Llm;

mod colors;

/// The long edge of the image the LLM sees.
const LLM_EDGE: u32 = 512;
/// JPEG quality of that image.
const LLM_JPEG_QUALITY: u8 = 85;

/// The `analyze` op: `max_pixels` is the decoding limit
/// (`THUMBNAIL_MAX_PIXELS`); without `llm` it returns colours only.
pub struct Analyze {
    pub max_pixels: u64,
    pub llm: Option<Arc<Llm>>,
}

impl Op for Analyze {
    fn kind(&self) -> &'static str {
        KIND_ANALYZE
    }

    fn waits(&self) -> bool {
        self.llm.is_some()
    }

    fn run(&self, task: &Assignment, core: &dyn CoreData) -> Result<Output, OpError> {
        Ok(match self.run_staged(task, core)? {
            Staged::Done(output) => output,
            Staged::Wait(wait) => wait(),
        })
    }

    fn run_staged(&self, task: &Assignment, core: &dyn CoreData) -> Result<Staged, OpError> {
        let done = |result| Ok(Staged::Done(Output::Json(TaskResult::Analyze(result))));
        if task.size > MAX_FULL_BYTES {
            return Err(OpError::permanent(format!(
                "the image ({} bytes) is over the worker's {} MiB read limit",
                task.size,
                MAX_FULL_BYTES / (1024 * 1024)
            )));
        }
        let data = core.content(task.task_id, None, MAX_FULL_BYTES)?;
        let task_id = task.task_id;
        let _span = tracing::info_span!("analyze", %task_id).entered();
        let Some(image) = decode(&data, self.max_pixels)? else {
            return done(AnalyzeResult::default());
        };
        // One resample of the full-resolution image: the colours reduce
        // this one further, the LLM sees it as it is.
        let image = reduced(image, LLM_EDGE);
        let colors = colors::dominant(&image);
        let Some(llm) = self.llm.clone() else {
            return done(AnalyzeResult {
                colors,
                keywords: None,
            });
        };
        let jpeg = match jpeg(&image) {
            Ok(jpeg) => jpeg,
            Err(e) => {
                tracing::warn!(error = %e, "encoding the LLM image failed; no keywords");
                return done(AnalyzeResult {
                    colors,
                    keywords: None,
                });
            }
        };
        Ok(Staged::Wait(Box::new(move || {
            let keywords = llm
                .keywords(&jpeg)
                .inspect_err(|e| tracing::warn!(%task_id, error = %e, "No keywords"))
                .ok();
            Output::Json(TaskResult::Analyze(AnalyzeResult { colors, keywords }))
        })))
    }
}

/// `image` reduced to `edge` on its long side (never enlarged).
fn reduced(image: DynamicImage, edge: u32) -> DynamicImage {
    let (w, h) = fit((image.width(), image.height()), edge);
    if (w, h) == (image.width(), image.height()) {
        image
    } else {
        image.thumbnail_exact(w, h)
    }
}

/// `image` as an RGB JPEG for the LLM.
fn jpeg(image: &DynamicImage) -> Result<Vec<u8>, image::ImageError> {
    let mut jpeg = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut jpeg, LLM_JPEG_QUALITY).encode_image(&image.to_rgb8())?;
    Ok(jpeg.into_inner())
}

#[cfg(test)]
mod tests;
