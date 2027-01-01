//! A tiny software rasteriser for STL thumbnails: an isometric view from
//! the front-right-top corner (Z up, as STL files for 3D printing are),
//! the model fitted and centred on a transparent canvas, flat Lambert
//! shading (one directional light + ambient, lit from both sides since STL
//! normals and windings are unreliable) and a depth buffer.

use image::{Rgba, RgbaImage};

use super::Triangle;
use crate::ops::OpError;

/// The view's screen axes in model space: right, up and toward the viewer
/// (camera at `(1, -1, 1)`).
const RIGHT: [f64; 3] = [
    std::f64::consts::FRAC_1_SQRT_2,
    std::f64::consts::FRAC_1_SQRT_2,
    0.0,
];
const UP: [f64; 3] = [
    -0.408_248_290_463_863,
    0.408_248_290_463_863,
    0.816_496_580_927_726,
];
const TOWARD: [f64; 3] = [
    0.577_350_269_189_626,
    -0.577_350_269_189_626,
    0.577_350_269_189_626,
];

/// Light direction in view space (from the upper left, toward the scene),
/// normalised.
const LIGHT: [f64; 3] = [
    -0.303_045_763_365_663,
    0.505_076_272_276_105,
    0.808_122_035_641_768,
];
const AMBIENT: f64 = 0.3;
const DIFFUSE: f64 = 0.7;
/// The model's colour: a neutral light blue-grey.
const COLOUR: [f64; 3] = [176.0, 190.0, 208.0];

/// `mesh` drawn on a canvas whose long edge is `edge` px, spending at most
/// `max_pixels` pixel tests; `None` when it draws nothing (no triangles, a
/// degenerate shape).
pub(super) fn render(
    mesh: &[Triangle],
    edge: u32,
    max_pixels: u64,
) -> Result<Option<RgbaImage>, OpError> {
    // In f64 every finite f32 projects without overflow, so a model of
    // giant (or tiny) coordinates is fitted like any other.
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in mesh.iter().flatten().map(project) {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let (w, h) = (hi[0] - lo[0], hi[1] - lo[1]);
    let extent = w.max(h);
    // No triangles (NaN) or one point: nothing to fit.
    if !(extent > 0.0 && extent.is_finite()) {
        return Ok(None);
    }
    let margin = f64::from(edge) / 32.0;
    let scale = (f64::from(edge) - 2.0 * margin) / extent;
    let side = |len: f64| ((len * scale + 2.0 * margin).round() as u32).clamp(1, edge);
    let (width, height) = (side(w), side(h));
    let depth = hi[2] - lo[2];
    let screen = |p: [f64; 3]| -> [f32; 3] {
        [
            ((p[0] - lo[0]) * scale + margin) as f32,
            ((hi[1] - p[1]) * scale + margin) as f32,
            if depth > 0.0 {
                ((p[2] - lo[2]) / depth) as f32
            } else {
                0.5
            },
        ]
    };

    let mut canvas = RgbaImage::new(width, height);
    let mut zbuf = vec![f32::NEG_INFINITY; width as usize * height as usize];
    let mut spent = 0u64;
    let mut drawn = false;
    for tri in mesh {
        let Some(colour) = shade(tri) else {
            continue;
        };
        let [a, b, c] = tri.map(|v| screen(project(&v)));
        let area = edge_fn(a, b, c);
        if area == 0.0 || !area.is_finite() {
            continue;
        }
        // Pixels whose centre may lie inside, clipped to the canvas.
        let span = |lo: f32, hi: f32, len: u32| {
            let first = (lo - 0.5).ceil().max(0.0) as u32;
            let last = ((hi - 0.5).floor() as i64).min(i64::from(len) - 1);
            (first, last)
        };
        let (x0, x1) = span(a[0].min(b[0]).min(c[0]), a[0].max(b[0]).max(c[0]), width);
        let (y0, y1) = span(a[1].min(b[1]).min(c[1]), a[1].max(b[1]).max(c[1]), height);
        if i64::from(x0) > x1 || i64::from(y0) > y1 {
            continue;
        }
        let (x1, y1) = (x1 as u32, y1 as u32);
        // The cost bound, checked before the triangle's pixels are tested.
        spent += u64::from(x1 - x0 + 1) * u64::from(y1 - y0 + 1);
        if spent > max_pixels {
            return Err(OpError::permanent(format!(
                "the STL is over the worker's rasterisation limit of {max_pixels} pixel tests"
            )));
        }
        let inv = 1.0 / area;
        for y in y0..=y1 {
            let py = y as f32 + 0.5;
            for x in x0..=x1 {
                let p = [x as f32 + 0.5, py, 0.0];
                let wa = edge_fn(b, c, p) * inv;
                let wb = edge_fn(c, a, p) * inv;
                let wc = edge_fn(a, b, p) * inv;
                if wa < 0.0 || wb < 0.0 || wc < 0.0 {
                    continue;
                }
                let z = wa * a[2] + wb * b[2] + wc * c[2];
                let i = y as usize * width as usize + x as usize;
                if z > zbuf[i] {
                    zbuf[i] = z;
                    canvas.put_pixel(x, y, colour);
                    drawn = true;
                }
            }
        }
    }
    Ok(drawn.then_some(canvas))
}

/// A model-space point in view space: right, up, toward the viewer.
fn project(v: &[f32; 3]) -> [f64; 3] {
    let p = v.map(f64::from);
    [dot(p, RIGHT), dot(p, UP), dot(p, TOWARD)]
}

/// The triangle's flat colour; `None` when it has no normal (degenerate).
fn shade(tri: &Triangle) -> Option<Rgba<u8>> {
    let [a, b, c] = tri.map(|v| v.map(f64::from));
    let (e1, e2) = (sub(b, a), sub(c, a));
    let n = [
        e1[1] * e2[2] - e1[2] * e2[1],
        e1[2] * e2[0] - e1[0] * e2[2],
        e1[0] * e2[1] - e1[1] * e2[0],
    ];
    let len = dot(n, n).sqrt();
    if !(len > 0.0 && len.is_finite()) {
        return None;
    }
    let view = [dot(n, RIGHT), dot(n, UP), dot(n, TOWARD)].map(|x| x / len);
    // Two-sided: the face turned toward the viewer.
    let facing = if view[2] < 0.0 {
        view.map(|x| -x)
    } else {
        view
    };
    let light = AMBIENT + DIFFUSE * dot(facing, LIGHT).max(0.0);
    let [r, g, b] = COLOUR.map(|c| (c * light).round().clamp(0.0, 255.0) as u8);
    Some(Rgba([r, g, b, 255]))
}

/// Twice the signed area of `(a, b, p)` in screen space.
fn edge_fn(a: [f32; 3], b: [f32; 3], p: [f32; 3]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
