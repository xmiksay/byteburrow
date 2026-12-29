//! `faces` (#120, ADR 0020): detect the faces of an image with YuNet, align
//! each by its five landmarks and embed it with the task's model (SFace,
//! or the optional FaceONNX) on tract — pure Rust, CPU. When core sends
//! the image's stored faces (another model detected them), detection is
//! skipped and those faces are embedded, so every model's embeddings hang
//! on the same `face` rows. Boxes and landmarks are normalised to the
//! EXIF-oriented image, the frame its thumbnails show.

pub mod align;
pub mod detect;
pub mod embed;
pub mod models;

use std::path::{Path, PathBuf};

use anyhow::Context;
use image::RgbImage;
use tract_onnx::prelude::*;

use super::{CoreData, MAX_FULL_BYTES, Op, OpError, Output};
use crate::api::{
    Assignment, BBox, DETECTOR_ID, DETECTOR_VERSION, DetectedFace, EmbedModelRef, FACEONNX,
    FaceModel, FacesParams, FacesResult, KIND_FACES, MAX_FACES, ModelRef, SFACE, StoredFace,
    TaskResult,
};
use detect::{Detector, RawFace};
use embed::Embedder;

/// A runnable tract model.
pub type Plan = TypedRunnableModel<TypedModel>;

/// Load an ONNX model with a fixed `1×3×h×w` f32 input and optimise it.
pub(crate) fn load_plan(path: &Path, w: u32, h: u32) -> anyhow::Result<Plan> {
    let shape = tvec![1, 3, i64::from(h), i64::from(w)];
    tract_onnx::onnx()
        .model_for_path(path)
        .with_context(|| format!("loading the ONNX model {}", path.display()))?
        .with_input_fact(0, InferenceFact::dt_shape(f32::datum_type(), shape))
        .context("setting the model's input shape")?
        .into_optimized()
        .context("optimising the model")?
        .into_runnable()
        .context("planning the model")
}

/// Where the op's models come from (`BYTEBURROW_WORKER__MODEL_DIR`,
/// `FACE_DETECT_MODEL`, `FACE_EMBED_MODEL`, `FACEONNX_MODEL`).
#[derive(Debug, Clone, PartialEq)]
pub struct FaceSettings {
    /// The download cache of the pinned models (`None`: no `MODEL_DIR` and
    /// no home directory — the op does not load).
    pub model_dir: Option<PathBuf>,
    /// Local YuNet / SFace files used instead of the pinned downloads.
    pub detect_model: Option<PathBuf>,
    pub embed_model: Option<PathBuf>,
    /// The optional FaceONNX model; unset = not served.
    pub faceonnx_model: Option<PathBuf>,
    /// Largest image decoded (the thumbnails' limit).
    pub max_pixels: u64,
}

/// The `faces` op.
pub struct Faces {
    detector: Detector,
    embedders: Vec<Embedder>,
    max_pixels: u64,
}

impl Faces {
    /// Resolve (download and verify) and load the models; a failure of
    /// YuNet or SFace means the worker does not serve `faces`, the optional
    /// FaceONNX only drops that model ([`optional_embedder`]).
    pub fn load(settings: &FaceSettings) -> anyhow::Result<Self> {
        let dir = settings
            .model_dir
            .as_deref()
            .context("no model cache directory: set BYTEBURROW_WORKER__MODEL_DIR (or HOME)")?;
        let fetch = &models::download;
        let yunet = models::resolve(&models::YUNET, dir, settings.detect_model.as_deref(), fetch)?;
        let sface = models::resolve(&models::SFACE, dir, settings.embed_model.as_deref(), fetch)?;
        let mut embedders = vec![Embedder::load(SFACE, &sface)?];
        embedders.extend(optional_embedder(settings.faceonnx_model.as_deref()));
        Ok(Self {
            detector: Detector::load(&yunet)?,
            embedders,
            max_pixels: settings.max_pixels,
        })
    }
}

impl Op for Faces {
    fn kind(&self) -> &'static str {
        KIND_FACES
    }

    fn models(&self) -> Vec<FaceModel> {
        self.embedders.iter().map(|e| e.model).collect()
    }

    fn run(&self, task: &Assignment, core: &dyn CoreData) -> Result<Output, OpError> {
        let params: FacesParams = serde_json::from_value(task.params.clone())
            .map_err(|e| OpError::permanent(format!("invalid faces params: {e}")))?;
        let embedder = self
            .embedders
            .iter()
            .find(|e| e.model.id == params.model_id && e.model.version == params.model_version)
            .ok_or_else(|| OpError::permanent("this worker does not serve the model"))?;
        if task.size > MAX_FULL_BYTES {
            return Err(OpError::permanent(format!(
                "the image ({} bytes) is over the worker's read limit",
                task.size
            )));
        }
        let data = core.content(task.task_id, None, MAX_FULL_BYTES)?;
        let _span = tracing::info_span!("faces", task_id = %task.task_id).entered();
        let faces = match super::thumbnails::decode(&data, self.max_pixels)? {
            Some(image) => self.faces(&image.to_rgb8(), params.faces, embedder)?,
            // Not an image after all: no faces.
            None => Vec::new(),
        };
        Ok(Output::Json(TaskResult::Faces(FacesResult {
            faces,
            detector: ModelRef {
                id: DETECTOR_ID.into(),
                version: DETECTOR_VERSION.into(),
            },
            model: EmbedModelRef {
                id: embedder.model.id.into(),
                version: embedder.model.version.into(),
                dim: embedder.model.dim,
            },
        })))
    }
}

impl Faces {
    fn faces(
        &self,
        image: &RgbImage,
        stored: Option<Vec<StoredFace>>,
        embedder: &Embedder,
    ) -> Result<Vec<DetectedFace>, OpError> {
        let dims = image.dimensions();
        // Each face normalised, with its landmarks in pixels for alignment.
        let faces: Vec<(StoredFace, [[f32; 2]; 5])> = match stored {
            Some(stored) => stored
                .into_iter()
                .map(|f| {
                    let px = to_pixels(&f.landmarks, dims);
                    (f, px)
                })
                .collect(),
            None => self
                .detector
                .detect(image)
                .map_err(|e| OpError::permanent(format!("{e:#}")))?
                .iter()
                .take(MAX_FACES)
                .map(|raw| (normalise(raw, dims), raw.landmarks))
                .collect(),
        };
        faces
            .into_iter()
            .map(|(face, px)| {
                let embedding = embedder
                    .embed(image, &px)
                    .map_err(|e| OpError::permanent(format!("{e:#}")))?;
                Ok(DetectedFace {
                    bbox: face.bbox,
                    landmarks: face.landmarks,
                    score: face.score,
                    embedding,
                })
            })
            .collect()
    }
}

/// The optional FaceONNX embedder at `path`: one that fails to load is
/// logged and left out, so the required SFace is still served.
pub fn optional_embedder(path: Option<&Path>) -> Option<Embedder> {
    let path = path?;
    Embedder::load(FACEONNX, path)
        .inspect_err(|e| {
            tracing::warn!(
                path = %path.display(),
                "Not serving {}: {e:#}",
                FACEONNX.id
            );
        })
        .ok()
}

/// A detection in pixels as a normalised face, clamped into the image.
pub fn normalise(raw: &RawFace, (w, h): (u32, u32)) -> StoredFace {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let [x, y, bw, bh] = raw.bbox;
    let (x0, y0) = ((x / w).clamp(0.0, 1.0), (y / h).clamp(0.0, 1.0));
    let (x1, y1) = (
        ((x + bw) / w).clamp(0.0, 1.0),
        ((y + bh) / h).clamp(0.0, 1.0),
    );
    // A box clamped to nothing keeps a sliver, so it stays a valid box.
    let tiny = 1e-4;
    let bbox = BBox {
        x: x0.min(1.0 - tiny),
        y: y0.min(1.0 - tiny),
        w: (x1 - x0).max(tiny).min(1.0 - x0.min(1.0 - tiny)),
        h: (y1 - y0).max(tiny).min(1.0 - y0.min(1.0 - tiny)),
    };
    StoredFace {
        bbox,
        landmarks: raw
            .landmarks
            .map(|[lx, ly]| [(lx / w).clamp(0.0, 1.0), (ly / h).clamp(0.0, 1.0)]),
        score: raw.score.clamp(0.0, 1.0),
    }
}

/// Normalised landmarks back in pixels of a `w`×`h` image.
pub fn to_pixels(landmarks: &[[f32; 2]; 5], (w, h): (u32, u32)) -> [[f32; 2]; 5] {
    landmarks.map(|[x, y]| [x * w as f32, y * h as f32])
}

#[cfg(test)]
mod tests;
