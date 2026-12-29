//! The `faces` op's contract (#120, ADR 0020): which embedding models exist,
//! what an assignment carries and what the worker returns. Core validates a
//! result with [`FacesResult::validate`] before storing it.

use serde::{Deserialize, Serialize};

/// Face detection + embedding of an image (worker-only).
pub const KIND_FACES: &str = "faces";

/// The detector the worker runs: YuNet (OpenCV Zoo, 2023mar).
pub const DETECTOR_ID: &str = "yunet";
pub const DETECTOR_VERSION: &str = "2023mar";

/// Most faces one result may carry.
pub const MAX_FACES: usize = 100;

/// An embedding model identity both sides know. Embeddings of different
/// identities are never compared (ADR 0020 decision 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaceModel {
    pub id: &'static str,
    pub version: &'static str,
    pub dim: usize,
}

impl FaceModel {
    /// `id/version`: the task's params key and the hello's announcement.
    pub fn key(&self) -> String {
        format!("{}/{}", self.id, self.version)
    }
}

/// SFace (OpenCV Zoo, 2021dec): the default, active model.
pub const SFACE: FaceModel = FaceModel {
    id: "sface",
    version: "2021dec",
    dim: 128,
};

/// FaceONNX recognition ResNet-27: optional, enabled by a local model path.
pub const FACEONNX: FaceModel = FaceModel {
    id: "faceonnx-recognition-resnet27",
    version: "1",
    dim: 512,
};

/// Every model identity core accepts results of.
pub const FACE_MODELS: [FaceModel; 2] = [SFACE, FACEONNX];

/// The known model with this id.
pub fn face_model(id: &str) -> Option<FaceModel> {
    FACE_MODELS.into_iter().find(|m| m.id == id)
}

/// The known model with this `id/version` key.
pub fn face_model_by_key(key: &str) -> Option<FaceModel> {
    FACE_MODELS.into_iter().find(|m| m.key() == key)
}

/// The hello's `models` value for the face models a worker serves.
pub fn announce_face_models(models: &[FaceModel]) -> serde_json::Value {
    serde_json::json!({ "faces": models.iter().map(FaceModel::key).collect::<Vec<_>>() })
}

/// The known face models a hello's `models` value announces.
pub fn announced_face_models(models: Option<&serde_json::Value>) -> Vec<FaceModel> {
    let Some(keys) = models
        .and_then(|m| m.get("faces"))
        .and_then(|f| f.as_array())
    else {
        return Vec::new();
    };
    let mut out: Vec<FaceModel> = keys
        .iter()
        .filter_map(|k| k.as_str().and_then(face_model_by_key))
        .collect();
    out.dedup();
    out
}

/// A face box, normalised to the (EXIF-oriented) image: 0..1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl BBox {
    /// Intersection over union with `other` (0 for degenerate boxes).
    pub fn iou(&self, other: &BBox) -> f32 {
        let (x1, y1) = (self.x.max(other.x), self.y.max(other.y));
        let x2 = (self.x + self.w).min(other.x + other.w);
        let y2 = (self.y + self.h).min(other.y + other.h);
        let inter = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
        let union = self.w * self.h + other.w * other.h - inter;
        if union > 0.0 { inter / union } else { 0.0 }
    }
}

/// The five YuNet landmarks (right eye, left eye, nose tip, right and left
/// mouth corner), normalised like [`BBox`].
pub type Landmarks = [[f32; 2]; 5];

/// A model identity in a result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub id: String,
    pub version: String,
}

/// An embedding model identity in a result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbedModelRef {
    pub id: String,
    pub version: String,
    pub dim: usize,
}

/// A face core already stored for the image (another model's detection),
/// sent so the worker only aligns and embeds (ADR 0020 decision 7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredFace {
    pub bbox: BBox,
    pub landmarks: Landmarks,
    pub score: f32,
}

/// A `faces` task's params: the model to embed with and, when the image
/// already has faces, those faces in `face_index` order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FacesParams {
    pub model_id: String,
    pub model_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub faces: Option<Vec<StoredFace>>,
}

/// One face of a result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DetectedFace {
    pub bbox: BBox,
    pub landmarks: Landmarks,
    /// Detection confidence, 0..1.
    pub score: f32,
    /// L2-normalised, `model.dim` components.
    pub embedding: Vec<f32>,
}

/// A `faces` result: every face of the image (none is an empty list).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FacesResult {
    pub faces: Vec<DetectedFace>,
    pub detector: ModelRef,
    pub model: EmbedModelRef,
}

/// Largest deviation of an embedding's L2 norm from 1.
const NORM_TOLERANCE: f32 = 0.01;
/// Room for rounding at the image edge.
const EDGE: f32 = 1e-3;

impl FacesResult {
    /// Check the result is one of `expected`'s, within its limits: the
    /// dimension, finite values, unit norm, boxes and landmarks inside the
    /// image, at most [`MAX_FACES`].
    pub fn validate(&self, expected: &FaceModel) -> Result<(), String> {
        if self.model.id != expected.id
            || self.model.version != expected.version
            || self.model.dim != expected.dim
        {
            return Err(format!(
                "result of model {}/{} ({}-dim), the task is for {} ({}-dim)",
                self.model.id,
                self.model.version,
                self.model.dim,
                expected.key(),
                expected.dim
            ));
        }
        if !identity_ok(&self.detector.id) || !identity_ok(&self.detector.version) {
            return Err("invalid detector identity".into());
        }
        if self.faces.len() > MAX_FACES {
            return Err(format!("more than {MAX_FACES} faces"));
        }
        for (i, face) in self.faces.iter().enumerate() {
            face.validate(expected.dim)
                .map_err(|e| format!("face {i}: {e}"))?;
        }
        Ok(())
    }
}

impl DetectedFace {
    fn validate(&self, dim: usize) -> Result<(), String> {
        let b = self.bbox;
        if ![b.x, b.y, b.w, b.h].iter().all(|v| v.is_finite())
            || b.x < 0.0
            || b.y < 0.0
            || b.w <= 0.0
            || b.h <= 0.0
            || b.x + b.w > 1.0 + EDGE
            || b.y + b.h > 1.0 + EDGE
        {
            return Err("bbox outside the image".into());
        }
        if !self
            .landmarks
            .iter()
            .flatten()
            .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
        {
            return Err("landmark outside the image".into());
        }
        if !(0.0..=1.0).contains(&self.score) {
            return Err("score outside 0..1".into());
        }
        if self.embedding.len() != dim {
            return Err(format!(
                "embedding has {} components, expected {dim}",
                self.embedding.len()
            ));
        }
        if !self.embedding.iter().all(|v| v.is_finite()) {
            return Err("embedding has a non-finite value".into());
        }
        let norm = self.embedding.iter().map(|v| v * v).sum::<f32>().sqrt();
        if (norm - 1.0).abs() > NORM_TOLERANCE {
            return Err(format!("embedding is not unit length (norm {norm})"));
        }
        Ok(())
    }
}

/// A model identity safe to name in SQL and file names: 1–64 of
/// `[a-z0-9._-]`.
pub fn identity_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

#[cfg(test)]
mod tests;
