//! YuNet face detection (OpenCV Zoo, 2023mar): the image is scaled to fit
//! a 640×640 canvas (never upscaled, padded right/bottom), fed as BGR
//! 0–255, and the 12 outputs — `cls_*`, `obj_*`, `bbox_*`, `kps_*` at
//! strides 8, 16, 32 — are decoded like OpenCV's `FaceDetectorYN`, then
//! non-maximum suppressed.

use anyhow::{Context, bail};
use image::{RgbImage, imageops};
use tract_onnx::prelude::*;

use super::Plan;

/// The square input the detector runs at.
pub const INPUT: u32 = 640;
const STRIDES: [usize; 3] = [8, 16, 32];
/// Minimum detection score (OpenCV Zoo's demo default).
pub const SCORE_THRESHOLD: f32 = 0.9;
/// IoU above which the lower-scored of two boxes is dropped.
const NMS_IOU: f32 = 0.3;

/// A detected face in input-canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawFace {
    /// x, y, w, h.
    pub bbox: [f32; 4],
    pub landmarks: [[f32; 2]; 5],
    pub score: f32,
}

/// The four outputs of one stride, flat (row-major over the grid).
#[derive(Debug, Default, Clone)]
pub struct StrideOutput {
    pub cls: Vec<f32>,
    pub obj: Vec<f32>,
    pub bbox: Vec<f32>,
    pub kps: Vec<f32>,
}

/// The loaded detector and the position of each named output.
pub struct Detector {
    plan: std::sync::Mutex<Plan>,
    /// For each stride: the output index of cls, obj, bbox, kps.
    outputs: [[usize; 4]; 3],
}

impl Detector {
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let plan = super::load_plan(path, INPUT, INPUT)?;
        let model = plan.model();
        let names: Vec<String> = model
            .output_outlets()?
            .iter()
            .map(|o| {
                model
                    .outlet_label(*o)
                    .map(str::to_string)
                    .unwrap_or_else(|| model.node(o.node).name.clone())
            })
            .collect();
        let mut outputs = [[0usize; 4]; 3];
        for (s, stride) in STRIDES.iter().enumerate() {
            for (k, kind) in ["cls", "obj", "bbox", "kps"].iter().enumerate() {
                let name = format!("{kind}_{stride}");
                outputs[s][k] = names
                    .iter()
                    .position(|n| *n == name)
                    .with_context(|| format!("YuNet output {name} missing (outputs: {names:?})"))?;
            }
        }
        Ok(Self {
            plan: std::sync::Mutex::new(plan),
            outputs,
        })
    }

    /// The faces of `image`, in `image`'s pixels, best first.
    pub fn detect(&self, image: &RgbImage) -> anyhow::Result<Vec<RawFace>> {
        let (w, h) = image.dimensions();
        let scale = (INPUT as f32 / w.max(h) as f32).min(1.0);
        let (sw, sh) = (
            ((w as f32 * scale).round() as u32).clamp(1, INPUT),
            ((h as f32 * scale).round() as u32).clamp(1, INPUT),
        );
        let scaled = imageops::resize(image, sw, sh, imageops::FilterType::Triangle);
        let mut data = vec![0f32; 3 * (INPUT * INPUT) as usize];
        let plane = (INPUT * INPUT) as usize;
        for (x, y, p) in scaled.enumerate_pixels() {
            let i = (y * INPUT + x) as usize;
            data[i] = f32::from(p[2]);
            data[plane + i] = f32::from(p[1]);
            data[2 * plane + i] = f32::from(p[0]);
        }
        let input: Tensor =
            tract_ndarray::Array4::from_shape_vec((1, 3, INPUT as usize, INPUT as usize), data)?
                .into();
        let result = {
            let plan = self.plan.lock().unwrap_or_else(|e| e.into_inner());
            plan.run(tvec![input.into()]).context("YuNet inference")?
        };
        let flat = |i: usize| -> anyhow::Result<Vec<f32>> {
            Ok(result[i].to_array_view::<f32>()?.iter().copied().collect())
        };
        let mut strides = Vec::with_capacity(3);
        for idx in &self.outputs {
            strides.push(StrideOutput {
                cls: flat(idx[0])?,
                obj: flat(idx[1])?,
                bbox: flat(idx[2])?,
                kps: flat(idx[3])?,
            });
        }
        let faces = nms(decode(&strides, INPUT as usize, SCORE_THRESHOLD)?, NMS_IOU);
        Ok(faces
            .into_iter()
            .map(|f| RawFace {
                bbox: f.bbox.map(|v| v / scale),
                landmarks: f.landmarks.map(|[x, y]| [x / scale, y / scale]),
                score: f.score,
            })
            .collect())
    }
}

/// Decode the per-stride outputs of a `size`×`size` input: a face per
/// anchor whose score √(cls·obj) reaches `threshold`.
pub fn decode(
    strides: &[StrideOutput],
    size: usize,
    threshold: f32,
) -> anyhow::Result<Vec<RawFace>> {
    let mut faces = Vec::new();
    for (out, stride) in strides.iter().zip(STRIDES) {
        let cols = size / stride;
        let cells = cols * (size / stride);
        if out.cls.len() != cells
            || out.obj.len() != cells
            || out.bbox.len() != 4 * cells
            || out.kps.len() != 10 * cells
        {
            bail!("YuNet stride {stride} outputs do not match a {size}px input");
        }
        let s = stride as f32;
        for idx in 0..cells {
            let score = (out.cls[idx].clamp(0.0, 1.0) * out.obj[idx].clamp(0.0, 1.0)).sqrt();
            if score < threshold {
                continue;
            }
            let (c, r) = ((idx % cols) as f32, (idx / cols) as f32);
            let b = &out.bbox[4 * idx..4 * idx + 4];
            let (cx, cy) = ((c + b[0]) * s, (r + b[1]) * s);
            let (w, h) = (b[2].exp() * s, b[3].exp() * s);
            let k = &out.kps[10 * idx..10 * idx + 10];
            let landmarks = std::array::from_fn(|i| [(k[2 * i] + c) * s, (k[2 * i + 1] + r) * s]);
            faces.push(RawFace {
                bbox: [cx - w / 2.0, cy - h / 2.0, w, h],
                landmarks,
                score,
            });
        }
    }
    Ok(faces)
}

/// Keep the best of every group of boxes overlapping above `iou`.
pub fn nms(mut faces: Vec<RawFace>, iou: f32) -> Vec<RawFace> {
    faces.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<RawFace> = Vec::new();
    for f in faces {
        if kept.iter().all(|k| overlap(&k.bbox, &f.bbox) <= iou) {
            kept.push(f);
        }
    }
    kept
}

fn overlap(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let (x1, y1) = (a[0].max(b[0]), a[1].max(b[1]));
    let (x2, y2) = (
        (a[0] + a[2]).min(b[0] + b[2]),
        (a[1] + a[3]).min(b[1] + b[3]),
    );
    let inter = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
    let union = a[2] * a[3] + b[2] * b[3] - inter;
    if union > 0.0 { inter / union } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Empty outputs for a `size` input, with one anchor at stride 8,
    /// cell (col 3, row 2) set to a confident face.
    fn synthetic(size: usize) -> Vec<StrideOutput> {
        let mut outs: Vec<StrideOutput> = STRIDES
            .iter()
            .map(|s| {
                let cells = (size / s) * (size / s);
                StrideOutput {
                    cls: vec![0.0; cells],
                    obj: vec![0.0; cells],
                    bbox: vec![0.0; 4 * cells],
                    kps: vec![0.0; 10 * cells],
                }
            })
            .collect();
        let cols = size / 8;
        let idx = 2 * cols + 3;
        let o = &mut outs[0];
        o.cls[idx] = 0.98;
        o.obj[idx] = 0.99;
        // Centre offset (0.5, 0.25) cells, size e^1 × e^0 cells.
        o.bbox[4 * idx..4 * idx + 4].copy_from_slice(&[0.5, 0.25, 1.0, 0.0]);
        for i in 0..5 {
            o.kps[10 * idx + 2 * i] = i as f32 * 0.1;
            o.kps[10 * idx + 2 * i + 1] = 0.5;
        }
        outs
    }

    #[test]
    fn an_anchor_decodes_to_its_box_landmarks_and_score() {
        let faces = decode(&synthetic(64), 64, 0.9).unwrap();
        assert_eq!(faces.len(), 1);
        let f = faces[0];
        assert!((f.score - (0.98f32 * 0.99).sqrt()).abs() < 1e-6);
        let (cx, cy) = ((3.0 + 0.5) * 8.0, (2.0 + 0.25) * 8.0);
        let w = 1f32.exp() * 8.0;
        let want = [cx - w / 2.0, cy - 4.0, w, 8.0];
        for (got, want) in f.bbox.iter().zip(want) {
            assert!((got - want).abs() < 1e-4, "{:?} vs {want:?}", f.bbox);
        }
        assert_eq!(f.landmarks[0], [24.0, 20.0]);
        assert!((f.landmarks[4][0] - (3.4 * 8.0)).abs() < 1e-4);
    }

    #[test]
    fn low_scores_and_mismatched_shapes_are_refused() {
        assert!(decode(&synthetic(64), 64, 0.99).unwrap().is_empty());
        assert!(decode(&synthetic(64), 128, 0.5).is_err());
    }

    #[test]
    fn nms_keeps_the_best_of_overlapping_boxes() {
        let face = |x: f32, score: f32| RawFace {
            bbox: [x, 0.0, 10.0, 10.0],
            landmarks: [[0.0; 2]; 5],
            score,
        };
        let kept = nms(vec![face(0.0, 0.8), face(1.0, 0.95), face(50.0, 0.9)], 0.3);
        let xs: Vec<f32> = kept.iter().map(|f| f.bbox[0]).collect();
        assert_eq!(xs, [1.0, 50.0]);
    }
}
