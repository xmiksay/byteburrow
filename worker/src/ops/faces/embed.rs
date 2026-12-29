//! Face embedders: an aligned crop in, an L2-normalised vector out.
//!
//! - SFace (2021dec): 112×112, RGB 0–255 (OpenCV's `FaceRecognizerSF`
//!   feeds the BGR crop with `swapRB`), 128-dim.
//! - FaceONNX ResNet-27 (optional): 128×128, BGR, `(p − 127.5) / 128`,
//!   512-dim — the preprocessing of the former `services/face-embed`; the
//!   crop is aligned to the same reference points scaled to 128.

use anyhow::{Context, bail};
use image::RgbImage;
use tract_onnx::prelude::*;

use super::Plan;
use super::align::{reference, similarity, warp};
use crate::api::{FACEONNX, FaceModel, SFACE};

/// How a model wants its input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preprocess {
    /// RGB, raw 0–255.
    Rgb255,
    /// BGR, `(p − 127.5) / 128`.
    BgrCentered,
}

/// The input side and preprocessing of a known model.
pub fn input_of(model: &FaceModel) -> Option<(u32, Preprocess)> {
    if *model == SFACE {
        Some((112, Preprocess::Rgb255))
    } else if *model == FACEONNX {
        Some((128, Preprocess::BgrCentered))
    } else {
        None
    }
}

/// A loaded embedder.
pub struct Embedder {
    pub model: FaceModel,
    /// `run` takes `&self` and builds a fresh state per call: tasks run
    /// inference concurrently, up to the worker's capacity.
    plan: Plan,
    size: u32,
    pre: Preprocess,
}

impl Embedder {
    pub fn load(model: FaceModel, path: &std::path::Path) -> anyhow::Result<Self> {
        let (size, pre) = input_of(&model).context("no preprocessing known for the model")?;
        let plan = super::load_plan(path, size, size)?;
        let embedder = Self {
            model,
            plan,
            size,
            pre,
        };
        // Fail at start, not on the first task, when the file is no such model.
        let dim = embedder.raw(&RgbImage::new(size, size))?.len();
        if dim != model.dim {
            bail!(
                "{} produces {dim}-dim vectors, expected {}",
                model.key(),
                model.dim
            );
        }
        Ok(embedder)
    }

    /// The embedding of the face at `landmarks` (image pixels) in `image`.
    pub fn embed(&self, image: &RgbImage, landmarks: &[[f32; 2]; 5]) -> anyhow::Result<Vec<f32>> {
        let m = similarity(landmarks, &reference(self.size)).context("degenerate landmarks")?;
        let crop = warp(image, &m, self.size).context("degenerate alignment")?;
        let raw = self.raw(&crop)?;
        normalize(raw).context("the model returned a zero vector")
    }

    fn raw(&self, crop: &RgbImage) -> anyhow::Result<Vec<f32>> {
        let input = to_tensor(crop, self.pre)?;
        let out = self
            .plan
            .run(tvec![input.into()])
            .context("embedding inference")?;
        Ok(out[0].to_array_view::<f32>()?.iter().copied().collect())
    }
}

/// `crop` as a `1×3×h×w` CHW tensor.
pub fn to_tensor(crop: &RgbImage, pre: Preprocess) -> anyhow::Result<Tensor> {
    let (w, h) = (crop.width() as usize, crop.height() as usize);
    let plane = w * h;
    let mut data = vec![0f32; 3 * plane];
    for (x, y, p) in crop.enumerate_pixels() {
        let i = y as usize * w + x as usize;
        let [r, g, b] = p.0.map(f32::from);
        let (c0, c1, c2) = match pre {
            Preprocess::Rgb255 => (r, g, b),
            Preprocess::BgrCentered => (
                (b - 127.5) / 128.0,
                (g - 127.5) / 128.0,
                (r - 127.5) / 128.0,
            ),
        };
        data[i] = c0;
        data[plane + i] = c1;
        data[2 * plane + i] = c2;
    }
    Ok(tract_ndarray::Array4::from_shape_vec((1, 3, h, w), data)?.into())
}

/// `v` scaled to unit length; `None` for a zero or non-finite vector.
pub fn normalize(v: Vec<f32>) -> Option<Vec<f32>> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    (norm.is_finite() && norm > 0.0).then(|| v.into_iter().map(|x| x / norm).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tensors_follow_each_models_channel_order_and_scale() {
        let img = RgbImage::from_fn(2, 1, |x, _| {
            if x == 0 {
                image::Rgb([10, 20, 30])
            } else {
                image::Rgb([110, 120, 130])
            }
        });
        let rgb = to_tensor(&img, Preprocess::Rgb255).unwrap();
        let s = rgb.as_slice::<f32>().unwrap();
        assert_eq!(s, &[10.0, 110.0, 20.0, 120.0, 30.0, 130.0]);
        let bgr = to_tensor(&img, Preprocess::BgrCentered).unwrap();
        let s = bgr.as_slice::<f32>().unwrap();
        let n = |v: f32| (v - 127.5) / 128.0;
        assert_eq!(
            s,
            &[n(30.0), n(130.0), n(20.0), n(120.0), n(10.0), n(110.0)]
        );
    }

    #[test]
    fn embeddings_are_unit_length() {
        let v = normalize(vec![3.0, 4.0]).unwrap();
        assert_eq!(v, [0.6, 0.8]);
        assert_eq!(normalize(vec![0.0, 0.0]), None);
        assert_eq!(normalize(vec![f32::NAN]), None);
    }

    #[test]
    fn every_known_model_has_an_input() {
        for m in crate::api::FACE_MODELS {
            assert!(input_of(&m).is_some(), "{m:?}");
        }
    }
}
