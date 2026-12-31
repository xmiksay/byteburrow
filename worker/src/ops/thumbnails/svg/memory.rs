//! The memory an SVG render can hold at once (#124): an upper bound on the
//! bytes of the pixmaps `resvg` 0.51 allocates — the canvas, a layer per
//! isolated group, a clip or mask pixmap per clipped or masked layer, a
//! tile per pattern use and the intermediate buffers `filtra` plans for a
//! filter —, summed along each nesting chain (a layer lives while its
//! children draw) and the largest chain taken (siblings draw one after the
//! other). It mirrors how `resvg` sizes them:
//!
//! - a filtered group's layer is its layer bounding box at the scale of its
//!   transform's columns (the rotation and skew are applied when the layer
//!   is composited), clipped to 5 × 5 canvases only while no filtered
//!   ancestor's transform rotates or skews — that cap is turned with the
//!   transform, so past one this bound takes the box alone;
//! - any other isolated group's layer is its transformed bounding box
//!   (plus `resvg`'s anti-aliasing margin), never larger than the pixmap it
//!   draws into;
//! - a pattern tile is the pattern's rectangle at its transform's scale.
//!
//! A drawing over [`MAX_LIVE_BYTES`] is refused before anything is drawn.

use resvg::tiny_skia::Transform;
use resvg::usvg::filtra_types::{Filter, Primitive};
use resvg::usvg::{ClipPath, Group, Mask, Node, Paint, Path, Pattern};

/// Most pixmap bytes alive at once: 20 canvases at the largest thumbnail
/// size (1280 × 1280 RGBA).
pub(crate) const MAX_LIVE_BYTES: u64 = 128 * 1024 * 1024;

/// `resvg`'s filter-region cap, in canvases per side.
const FILTER_CAP: f64 = 5.0;
/// `resvg` widens a layer by 2 px on each side; one more for rounding.
const LAYER_MARGIN: f64 = 5.0;

/// The pixel size of a pixmap drawn into.
#[derive(Clone, Copy)]
struct Size {
    w: f64,
    h: f64,
}

impl Size {
    /// RGBA bytes; a size that is no number counts as unbounded.
    fn bytes(self) -> u64 {
        let bytes = self.w.max(0.0) * self.h.max(0.0) * 4.0;
        if bytes.is_nan() {
            u64::MAX
        } else {
            bytes as u64
        }
    }
}

/// The most bytes rendering `root` with `transform` onto a `width` ×
/// `height` canvas holds at once, the canvas included.
pub(crate) fn peak_bytes(root: &Group, transform: Transform, width: u32, height: u32) -> u64 {
    let canvas = Size {
        w: f64::from(width),
        h: f64::from(height),
    };
    let cap = Size {
        w: canvas.w * FILTER_CAP,
        h: canvas.h * FILTER_CAP,
    };
    canvas
        .bytes()
        .saturating_add(group(root, transform, canvas, Some(cap)))
}

/// The most bytes drawing `g`'s children into a `target` pixmap adds;
/// `cap` is the filter-region cap while it is known.
fn group(g: &Group, ts: Transform, target: Size, cap: Option<Size>) -> u64 {
    g.children()
        .iter()
        .map(|node| match node {
            Node::Group(child) => isolated(child, ts, target, cap),
            Node::Path(path) => patterns(path, ts, cap),
            // Images resolve to nothing; text is not drawn.
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

/// A group's own layer, and what its children, filters, clip path and mask
/// add on top of it.
fn isolated(g: &Group, ts: Transform, target: Size, cap: Option<Size>) -> u64 {
    let ts = ts.pre_concat(g.transform());
    if !g.should_isolate() {
        return group(g, ts, target, cap);
    }
    let Some(bbox) = g.layer_bounding_box() else {
        return 0;
    };
    let (size, inner, cap) = if g.filters().is_empty() {
        let Some(b) = bbox.transform(ts) else {
            return 0;
        };
        let size = Size {
            w: (f64::from(b.width()) + LAYER_MARGIN).min(target.w),
            h: (f64::from(b.height()) + LAYER_MARGIN).min(target.h),
        };
        (size, ts, cap)
    } else {
        let (sx, sy) = ts.get_scale();
        let cap = cap.filter(|_| ts.kx == 0.0 && ts.ky == 0.0);
        let mut size = Size {
            w: (f64::from(bbox.width()) * f64::from(sx)).ceil().max(1.0),
            h: (f64::from(bbox.height()) * f64::from(sy)).ceil().max(1.0),
        };
        if let Some(cap) = cap {
            size.w = size.w.min(cap.w);
            size.h = size.h.min(cap.h);
        }
        let inner = Transform::from_row(sx, 0.0, 0.0, sy, -bbox.x() * sx, -bbox.y() * sy);
        (size, inner, cap)
    };
    let layer = size.bytes();
    if layer > MAX_LIVE_BYTES {
        return layer;
    }
    let mut peak = group(g, inner, size, cap);
    for filter in g.filters() {
        peak = peak.max(filter_bytes(filter, inner, size, cap));
    }
    if let Some(clip) = g.clip_path() {
        peak = peak.max(clip_bytes(clip, inner, size));
    }
    if let Some(mask) = g.mask() {
        peak = peak.max(mask_bytes(mask, inner, size, cap));
    }
    layer.saturating_add(peak)
}

/// The buffers `filtra` plans for `filter` on a `size` layer, plus the most
/// a filter image drawn into one of them adds.
fn filter_bytes(filter: &Filter<Group>, ts: Transform, size: Size, cap: Option<Size>) -> u64 {
    let plan = filtra::Plan::new(
        filter,
        filtra::Transform::new(ts.sx, ts.sy, ts.tx, ts.ty),
        size.w as u32,
        size.h as u32,
    );
    let buffers = (plan.buffer_count() as u64)
        .saturating_mul(plan.buffer_size())
        .saturating_mul(4);
    let images = filter
        .nodes()
        .iter()
        .filter_map(|node| match &node.primitive {
            Primitive::Image(root) => {
                Some(group(root, Transform::from_scale(ts.sx, ts.sy), size, cap))
            }
            _ => None,
        })
        .max()
        .unwrap_or(0);
    buffers.saturating_add(images)
}

/// A clip path applied to a `size` layer: its pixmap, then a nested clip
/// path's or a clipped child's, and the alpha mask made from it.
fn clip_bytes(clip: &ClipPath, ts: Transform, size: Size) -> u64 {
    let pixmap = size.bytes();
    let children = clip_children(clip.root(), ts.pre_concat(clip.transform()), size);
    let nested = clip.clip_path().map_or(0, |c| clip_bytes(c, ts, size));
    pixmap.saturating_add(children.max(nested).max(pixmap / 4))
}

/// What a clip path's children add: a child with a clip path of its own is
/// drawn on a pixmap of its own first.
fn clip_children(g: &Group, ts: Transform, size: Size) -> u64 {
    g.children()
        .iter()
        .map(|node| match node {
            Node::Path(path) => patterns(path, ts, None),
            Node::Group(child) => {
                let ts = ts.pre_concat(child.transform());
                let inner = clip_children(child, ts, size);
                match child.clip_path() {
                    Some(clip) => size
                        .bytes()
                        .saturating_add(inner.max(clip_bytes(clip, ts, size))),
                    None => inner,
                }
            }
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

/// A mask applied to a `size` layer: its pixmap and alpha region while its
/// content draws, then a nested mask's, and the mask made from it.
fn mask_bytes(mask: &Mask, ts: Transform, size: Size, cap: Option<Size>) -> u64 {
    if mask.root().children().is_empty() {
        return 0;
    }
    let pixmap = size.bytes();
    let content = (pixmap / 4).saturating_add(group(mask.root(), ts, size, cap));
    let nested = mask.mask().map_or(0, |m| mask_bytes(m, ts, size, cap));
    pixmap.saturating_add(content.max(nested).max(pixmap / 4))
}

/// The pattern tiles a path's fill or stroke draws (one at a time).
fn patterns(path: &Path, ts: Transform, cap: Option<Size>) -> u64 {
    let fill = path.fill().map(|f| f.paint());
    let stroke = path.stroke().map(|s| s.paint());
    [fill, stroke]
        .into_iter()
        .flatten()
        .map(|paint| match paint {
            Paint::Pattern(pattern) => tile(pattern, ts, cap),
            _ => 0,
        })
        .max()
        .unwrap_or(0)
}

/// A pattern's tile and what its content adds.
fn tile(pattern: &Pattern, ts: Transform, cap: Option<Size>) -> u64 {
    let (sx, sy) = ts.pre_concat(pattern.transform()).get_scale();
    let rect = pattern.rect();
    let size = Size {
        w: (f64::from(rect.width()) * f64::from(sx)).round(),
        h: (f64::from(rect.height()) * f64::from(sy)).round(),
    };
    if !(size.w >= 1.0 && size.h >= 1.0) {
        return 0;
    }
    let bytes = size.bytes();
    if bytes > MAX_LIVE_BYTES {
        return bytes;
    }
    let inner = Transform::from_scale(
        (size.w / f64::from(rect.width())) as f32,
        (size.h / f64::from(rect.height())) as f32,
    );
    bytes.saturating_add(group(pattern.root(), inner, size, cap))
}
