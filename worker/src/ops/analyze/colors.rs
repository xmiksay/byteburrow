//! Dominant colours: every pixel of a downscaled image named by its nearest
//! [`PALETTE`] colour under CIELAB ΔE (the former colour-classifier's
//! method), the most frequent names with their shares.

use std::sync::OnceLock;

use image::DynamicImage;

use crate::api::{ColorShare, DOMINANT_COLORS, PALETTE};
use crate::ops::thumbnails::fit;

/// The long edge the image is reduced to first: enough pixels for stable
/// shares, few enough to classify each.
const SAMPLE_EDGE: u32 = 64;
/// Pixels more transparent than this are not part of the picture.
const MIN_ALPHA: u8 = 128;

/// CIELAB coordinates (L*, a*, b*), D65 white.
type Lab = [f64; 3];

/// The [`DOMINANT_COLORS`] most frequent palette names of `image`, most
/// frequent first (ties by name), shares rounded to 0.001; empty for an
/// image without an opaque pixel.
pub(crate) fn dominant(image: &DynamicImage) -> Vec<ColorShare> {
    let (w, h) = fit((image.width(), image.height()), SAMPLE_EDGE);
    let sample = if (w, h) == (image.width(), image.height()) {
        image.to_rgba8()
    } else {
        image.thumbnail_exact(w, h).to_rgba8()
    };
    let mut counts = [0u32; PALETTE.len()];
    for p in sample.pixels().filter(|p| p[3] >= MIN_ALPHA) {
        counts[nearest([p[0], p[1], p[2]])] += 1;
    }
    let total: u32 = counts.iter().sum();
    if total == 0 {
        return Vec::new();
    }
    let mut ranked: Vec<usize> = (0..PALETTE.len()).filter(|&i| counts[i] > 0).collect();
    ranked.sort_by(|&a, &b| {
        counts[b]
            .cmp(&counts[a])
            .then(PALETTE[a].0.cmp(PALETTE[b].0))
    });
    ranked
        .into_iter()
        .take(DOMINANT_COLORS)
        .map(|i| ColorShare {
            name: PALETTE[i].0.to_string(),
            share: (f64::from(counts[i]) / f64::from(total) * 1000.0).floor() / 1000.0,
        })
        .collect()
}

/// Index of the palette colour nearest to `rgb` (ties: the earlier name in
/// alphabetical order).
pub(crate) fn nearest(rgb: [u8; 3]) -> usize {
    let query = lab(rgb);
    let labs = palette_lab();
    let mut best = 0;
    let mut best_dist = f64::INFINITY;
    for (i, anchor) in labs.iter().enumerate() {
        let dist = delta_e_squared(query, *anchor);
        if dist < best_dist || (dist == best_dist && PALETTE[i].0 < PALETTE[best].0) {
            best = i;
            best_dist = dist;
        }
    }
    best
}

fn palette_lab() -> &'static [Lab] {
    static LAB: OnceLock<Vec<Lab>> = OnceLock::new();
    LAB.get_or_init(|| PALETTE.iter().map(|(_, rgb)| lab(*rgb)).collect())
}

/// Squared ΔE (CIE76): monotonic in ΔE, no square root needed.
fn delta_e_squared(a: Lab, b: Lab) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum()
}

/// sRGB → linear → XYZ (D65) → CIELAB.
fn lab([r, g, b]: [u8; 3]) -> Lab {
    let lin = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c > 0.04045 {
            ((c + 0.055) / 1.055).powf(2.4)
        } else {
            c / 12.92
        }
    };
    let (r, g, b) = (lin(r), lin(g), lin(b));
    let x = r * 0.4124564 + g * 0.3575761 + b * 0.1804375;
    let y = r * 0.2126729 + g * 0.7151522 + b * 0.0721750;
    let z = r * 0.0193339 + g * 0.1191920 + b * 0.9503041;
    let f = |t: f64| {
        const EPSILON: f64 = 216.0 / 24389.0;
        const KAPPA: f64 = 24389.0 / 27.0;
        if t > EPSILON {
            t.cbrt()
        } else {
            (KAPPA * t + 16.0) / 116.0
        }
    };
    let (fx, fy, fz) = (f(x / 0.95047), f(y), f(z / 1.08883));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}
