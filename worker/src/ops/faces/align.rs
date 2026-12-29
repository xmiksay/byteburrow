//! Face alignment: the similarity transform (rotation, uniform scale,
//! translation) that maps the five detected landmarks onto the standard
//! ArcFace/SFace reference points in least squares, and the warp of the
//! image through it into the embedder's input square (bilinear) — what
//! OpenCV's `FaceRecognizerSF::alignCrop` does.

use image::{Rgb, RgbImage};

/// The reference landmarks of a 112×112 aligned face (right eye, left eye,
/// nose tip, right and left mouth corner).
pub const REFERENCE_112: [[f32; 2]; 5] = [
    [38.2946, 51.6963],
    [73.5318, 51.5014],
    [56.0252, 71.7366],
    [41.5493, 92.3655],
    [70.7299, 92.2041],
];

/// A 2×3 affine matrix `[a, -b, tx, b, a, ty]` (row-major).
pub type Affine = [f32; 6];

/// The reference points for a `size`×`size` crop.
pub fn reference(size: u32) -> [[f32; 2]; 5] {
    let s = size as f32 / 112.0;
    REFERENCE_112.map(|[x, y]| [x * s, y * s])
}

/// The least-squares similarity transform taking `src` onto `dst`; `None`
/// when the source points coincide (no scale can be estimated).
pub fn similarity(src: &[[f32; 2]; 5], dst: &[[f32; 2]; 5]) -> Option<Affine> {
    let n = src.len() as f32;
    let mean = |p: &[[f32; 2]; 5]| {
        let (x, y) = p.iter().fold((0.0, 0.0), |(x, y), q| (x + q[0], y + q[1]));
        [x / n, y / n]
    };
    let (ms, md) = (mean(src), mean(dst));
    let (mut num_a, mut num_b, mut den) = (0.0f32, 0.0f32, 0.0f32);
    for (s, d) in src.iter().zip(dst) {
        let (sx, sy) = (s[0] - ms[0], s[1] - ms[1]);
        let (dx, dy) = (d[0] - md[0], d[1] - md[1]);
        num_a += sx * dx + sy * dy;
        num_b += sx * dy - sy * dx;
        den += sx * sx + sy * sy;
    }
    if den <= f32::EPSILON {
        return None;
    }
    let (a, b) = (num_a / den, num_b / den);
    let tx = md[0] - (a * ms[0] - b * ms[1]);
    let ty = md[1] - (b * ms[0] + a * ms[1]);
    Some([a, -b, tx, b, a, ty])
}

/// Apply `m` to a point.
pub fn apply(m: &Affine, [x, y]: [f32; 2]) -> [f32; 2] {
    [m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]]
}

/// The `size`×`size` crop of `image` whose pixel `p` shows `image` at
/// `m⁻¹(p)`; outside the image is black.
pub fn warp(image: &RgbImage, m: &Affine, size: u32) -> Option<RgbImage> {
    // Inverse of [[a, -b], [b, a]] is [[a, b], [-b, a]] / (a² + b²).
    let (a, b) = (m[0], m[3]);
    let det = a * a + b * b;
    if det <= f32::EPSILON {
        return None;
    }
    let inv = |[u, v]: [f32; 2]| {
        let (x, y) = (u - m[2], v - m[5]);
        [(a * x + b * y) / det, (-b * x + a * y) / det]
    };
    Some(RgbImage::from_fn(size, size, |u, v| {
        sample(image, inv([u as f32, v as f32]))
    }))
}

/// Bilinear sample of `image` at `(x, y)`; black outside.
fn sample(image: &RgbImage, [x, y]: [f32; 2]) -> Rgb<u8> {
    let (w, h) = (image.width() as i64, image.height() as i64);
    let (x0, y0) = (x.floor() as i64, y.floor() as i64);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let px = |xi: i64, yi: i64| -> [f32; 3] {
        if xi < 0 || yi < 0 || xi >= w || yi >= h {
            return [0.0; 3];
        }
        let p = image.get_pixel(xi as u32, yi as u32);
        [p[0] as f32, p[1] as f32, p[2] as f32]
    };
    let (p00, p10, p01, p11) = (
        px(x0, y0),
        px(x0 + 1, y0),
        px(x0, y0 + 1),
        px(x0 + 1, y0 + 1),
    );
    let mut out = [0u8; 3];
    for c in 0..3 {
        let top = p00[c] * (1.0 - fx) + p10[c] * fx;
        let bottom = p01[c] * (1.0 - fx) + p11[c] * fx;
        out[c] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
    }
    Rgb(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3
    }

    #[test]
    fn the_reference_maps_onto_itself() {
        let m = similarity(&REFERENCE_112, &REFERENCE_112).unwrap();
        for (got, want) in m.iter().zip([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]) {
            assert!((got - want).abs() < 1e-4, "{m:?}");
        }
    }

    #[test]
    fn a_rotated_scaled_shifted_face_is_recovered_exactly() {
        // The reference rotated by 30°, scaled ×2.5 and moved: the
        // transform back must map every landmark onto the reference.
        let (s, t) = (2.5f32, 30f32.to_radians());
        let src = REFERENCE_112.map(|[x, y]| {
            [
                s * (t.cos() * x - t.sin() * y) + 300.0,
                s * (t.sin() * x + t.cos() * y) + 120.0,
            ]
        });
        let m = similarity(&src, &REFERENCE_112).unwrap();
        for (p, q) in src.iter().zip(REFERENCE_112) {
            assert!(close(apply(&m, *p), q), "{:?} vs {q:?}", apply(&m, *p));
        }
        // Scale and rotation come out as the inverse ones.
        let scale = (m[0] * m[0] + m[3] * m[3]).sqrt();
        assert!((scale - 1.0 / s).abs() < 1e-4, "{scale}");
        assert!((m[3].atan2(m[0]) + t).abs() < 1e-4);
    }

    #[test]
    fn coinciding_points_have_no_transform() {
        assert_eq!(similarity(&[[5.0, 5.0]; 5], &REFERENCE_112), None);
    }

    #[test]
    fn the_warp_samples_through_the_inverse() {
        // A 4×4 image with one white pixel at (2, 1); shift by (+1, +2).
        let mut img = RgbImage::new(4, 4);
        img.put_pixel(2, 1, Rgb([255, 255, 255]));
        let shift: Affine = [1.0, 0.0, 1.0, 0.0, 1.0, 2.0];
        let out = warp(&img, &shift, 5).unwrap();
        assert_eq!(out.get_pixel(3, 3), &Rgb([255, 255, 255]));
        assert_eq!(out.get_pixel(2, 1), &Rgb([0, 0, 0]));
        assert_eq!(out.get_pixel(0, 0), &Rgb([0, 0, 0]), "outside is black");
        assert_eq!(reference(224)[0], [38.2946 * 2.0, 51.6963 * 2.0]);
    }
}
