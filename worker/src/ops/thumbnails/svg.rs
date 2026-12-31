//! SVG for `thumbnails` (#124): rasterised with `resvg`/`usvg` (pure Rust),
//! sandboxed:
//!
//! - Nothing outside the file is read: every `<image>`/`<feImage>` href —
//!   a file path, a URL or a `data:` URL alike — resolves to nothing (the
//!   element is not drawn), `usvg` follows only `#id` references inside the
//!   document and never fetches CSS. No fonts are bundled or loaded (the
//!   `text` feature is off), so text is not drawn at all.
//! - Limits: at most [`MAX_SVG_BYTES`] of UTF-8 markup, [`MAX_XML_NODES`]
//!   XML nodes nested at most [`MAX_DEPTH`] deep, at most [`MAX_RENDER_NODES`]
//!   nodes once `<use>` is expanded and again once patterns, clip paths,
//!   masks and filters are counted per use, at most [`MAX_FILTER_COST`]
//!   of filter work counted per use too (a primitive weighs what it costs
//!   per pixel: a convolution its kernel size — the one primitive whose
//!   cost its parameters can make unbounded —, turbulence its octaves),
//!   at most [`memory::MAX_LIVE_BYTES`] of pixmaps alive at once (layers,
//!   clip and mask pixmaps, pattern tiles and filter buffers along a
//!   nesting chain, see [`memory`]), and
//!   [`RENDER_BUDGET`] of render time — checked before every node drawn,
//!   so it bounds a render only together with the limits above, which
//!   bound what one node costs: plain groups (`<g>` layers
//!   without opacity, clip, mask, filter or blend mode) are walked node by
//!   node, only an isolated group is drawn in one piece. The op waits for
//!   the render thread to end, so an abandoned render keeps the op's
//!   capacity slot until it stops and never runs on in the background. The
//!   canvas is the thumbnail itself: the drawing is scaled so its long edge
//!   is the largest thumbnail size, whatever size it declares.
//!
//! Markup that does not parse, or declares no usable size, is "no
//! thumbnail"; a file over a limit fails permanently by design (like a
//! raster image over the pixel limit, #119), so `task.last_error` says
//! why — clients show the type icon either way.

mod expansion;
mod memory;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use image::{DynamicImage, RgbaImage};
use resvg::tiny_skia::{Pixmap, PixmapMut, Transform};
use resvg::usvg::filtra_types::Primitive;
use resvg::usvg::{self, Group, ImageHrefResolver, Node, Resolvers, Tree, roxmltree};

use crate::ops::OpError;

/// The content type rendered here.
pub(crate) const SVG_TYPE: &str = "image/svg+xml";
/// Largest SVG file read.
pub(crate) const MAX_SVG_BYTES: u64 = 8 * 1024 * 1024;
/// Most XML nodes (elements, text, comments) parsed.
pub(crate) const MAX_XML_NODES: u32 = 100_000;
/// Deepest element nesting (`<use>` expansion included).
pub(crate) const MAX_DEPTH: u32 = 64;
/// Most nodes rendered, references expanded.
pub(crate) const MAX_RENDER_NODES: u64 = 100_000;
/// Most filter work applied, counted per use, in units of one cheap
/// primitive (see [`primitive_cost`]): each primitive renders a layer of up
/// to 5 × 5 canvases (`resvg`'s filter region cap), so filters are what
/// makes one node expensive.
pub(crate) const MAX_FILTER_COST: u64 = 32;
/// Kernel entries of a convolution that cost one unit: a 3 × 3 kernel is
/// as cheap as any other primitive.
const CONVOLVE_UNIT: u64 = 9;
/// Turbulence octaves that cost one unit (`filtra` stops at 24).
const OCTAVES_UNIT: u64 = 8;
/// Longest render.
pub(crate) const RENDER_BUDGET: Duration = Duration::from_secs(15);
/// The render thread's stack: `usvg` and `resvg` recurse per nesting level
/// and reference.
const STACK_BYTES: usize = 64 * 1024 * 1024;

/// `data` rendered with its long edge `edge` pixels (aspect kept); `None`
/// when it is no renderable SVG. Runs on a thread of its own (for its
/// stack) and returns once that thread has ended: past [`RENDER_BUDGET`]
/// the render stops at its next node.
pub(crate) fn rasterize(data: Vec<u8>, edge: u32) -> Result<Option<DynamicImage>, OpError> {
    rasterize_within(data, edge, RENDER_BUDGET)
}

fn rasterize_within(
    data: Vec<u8>,
    edge: u32,
    budget: Duration,
) -> Result<Option<DynamicImage>, OpError> {
    let deadline = Instant::now() + budget;
    std::thread::Builder::new()
        .name("svg-render".into())
        .stack_size(STACK_BYTES)
        .spawn(move || render(&data, edge, deadline))
        .map_err(|e| OpError::retryable(format!("starting the SVG render thread: {e}")))?
        .join()
        .unwrap_or_else(|_| Err(OpError::permanent("the SVG renderer panicked")))
}

fn over_time() -> OpError {
    OpError::permanent(format!(
        "the SVG did not render within {}s",
        RENDER_BUDGET.as_secs()
    ))
}

fn limit(what: impl std::fmt::Display) -> OpError {
    OpError::permanent(format!("the SVG is over the worker's limit: {what}"))
}

fn render(data: &[u8], edge: u32, deadline: Instant) -> Result<Option<DynamicImage>, OpError> {
    let Some(tree) = parse(data)? else {
        return Ok(None);
    };
    let cost = render_cost(tree.root(), &mut HashMap::new(), 0);
    if cost.nodes > MAX_RENDER_NODES {
        return Err(limit(format!(
            "more than {MAX_RENDER_NODES} rendered nodes"
        )));
    }
    if cost.filters > MAX_FILTER_COST {
        return Err(limit(format!(
            "filters costing more than {MAX_FILTER_COST} primitives"
        )));
    }
    let size = tree.size();
    let long = size.width().max(size.height());
    let side = |v: f32| ((v * edge as f32 / long).round() as u32).clamp(1, edge);
    let (w, h) = (side(size.width()), side(size.height()));
    let transform = Transform::from_scale(w as f32 / size.width(), h as f32 / size.height());
    if memory::peak_bytes(tree.root(), transform, w, h) > memory::MAX_LIVE_BYTES {
        return Err(limit(format!(
            "more than {} MiB of layers at once",
            memory::MAX_LIVE_BYTES / (1024 * 1024)
        )));
    }
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return Ok(None);
    };
    draw(tree.root(), transform, &mut pixmap.as_mut(), deadline)?;
    let image = RgbaImage::from_raw(w, h, pixmap.take_demultiplied())
        .ok_or_else(|| OpError::permanent("the SVG canvas has an unexpected size"))?;
    Ok(Some(DynamicImage::ImageRgba8(image)))
}

/// Draw `group`'s children as `resvg::render` does, with a deadline check
/// before each: a group `resvg` draws straight onto the canvas (not
/// isolated into a layer of its own) is walked node by node, so an editor's
/// single top-level layer does not hide the drawing from the checks.
fn draw(
    group: &Group,
    transform: Transform,
    pixmap: &mut PixmapMut,
    deadline: Instant,
) -> Result<(), OpError> {
    for node in group.children() {
        if Instant::now() > deadline {
            return Err(over_time());
        }
        match node {
            Node::Group(child) if !child.should_isolate() => {
                draw(
                    child,
                    transform.pre_concat(child.transform()),
                    pixmap,
                    deadline,
                )?;
            }
            // `render_node` draws a node at its bounding box's origin (for
            // a pixmap of its own); shifted back, the node lands where
            // `resvg::render` puts it.
            _ => {
                if let Some(bbox) = node.abs_layer_bounding_box() {
                    let at = transform.pre_translate(bbox.x(), bbox.y());
                    resvg::render_node(node, at, pixmap);
                }
            }
        }
    }
    Ok(())
}

/// The SVG tree of `data` under the sandbox options; `None` when it does
/// not parse.
fn parse(data: &[u8]) -> Result<Option<Tree>, OpError> {
    let Ok(text) = std::str::from_utf8(data) else {
        return Ok(None);
    };
    let xml_opt = roxmltree::ParsingOptions {
        allow_dtd: true,
        nodes_limit: MAX_XML_NODES,
        // External entities (`<!ENTITY x SYSTEM "file:…">`) stay unresolved.
        entity_resolver: None,
    };
    let doc = match roxmltree::Document::parse_with_options(text, xml_opt) {
        Ok(doc) => doc,
        Err(roxmltree::Error::NodesLimitReached) => {
            return Err(limit(format!("more than {MAX_XML_NODES} XML nodes")));
        }
        Err(_) => return Ok(None),
    };
    expansion::check(&doc)?;
    let opt = usvg::Options {
        resources_dir: None,
        max_depth: MAX_DEPTH,
        ..usvg::Options::default()
    };
    let resolvers = Resolvers {
        image_href: ImageHrefResolver {
            resolve_data: Box::new(|_, _, _, _| None),
            resolve_string: Box::new(|_, _, _| None),
        },
    };
    match Tree::from_xmltree(&doc, &opt, &resolvers) {
        Ok(tree) => Ok(Some(tree)),
        Err(
            usvg::Error::ElementsLimitReached
            | usvg::Error::ParsingFailed(roxmltree::Error::NodesLimitReached),
        ) => Err(limit(format!("nested deeper than {MAX_DEPTH}"))),
        Err(_) => Ok(None),
    }
}

/// What rendering a group costs: the nodes drawn and the filter work
/// applied ([`primitive_cost`] units).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Cost {
    nodes: u64,
    filters: u64,
}

impl Cost {
    const OVER: Cost = Cost {
        nodes: u64::MAX,
        filters: u64::MAX,
    };

    fn add(&mut self, other: Cost) {
        self.nodes = self.nodes.saturating_add(other.nodes);
        self.filters = self.filters.saturating_add(other.filters);
    }
}

/// The cost of rendering `group`, each pattern, clip path, mask and filter
/// image counted per use, and so each filter. Shared groups are computed
/// once (by address), so the count is cheap however large it gets;
/// saturates instead of recursing past [`MAX_DEPTH`] levels of references.
fn render_cost(group: &Group, memo: &mut HashMap<*const Group, Cost>, depth: u32) -> Cost {
    if depth > MAX_DEPTH {
        return Cost::OVER;
    }
    if let Some(cost) = memo.get(&std::ptr::from_ref(group)) {
        return *cost;
    }
    let mut total = Cost::default();
    for node in group.children() {
        total.add(Cost {
            nodes: 1,
            filters: 0,
        });
        if let Node::Group(child) = node {
            let primitives = child.filters().iter().flat_map(|f| f.nodes());
            total.add(Cost {
                nodes: 0,
                filters: primitives
                    .map(|n| primitive_cost(&n.primitive))
                    .fold(0, u64::saturating_add),
            });
            total.add(render_cost(child, memo, depth + 1));
        }
        node.subroots(|sub| total.add(render_cost(sub, memo, depth + 1)));
    }
    memo.insert(std::ptr::from_ref(group), total);
    total
}

/// What one filter primitive costs per pixel of its region, in units of a
/// cheap one. Only these two grow with their parameters in `filtra`:
/// morphology is van Herk/Gil-Werman (independent of its radius), blurs
/// are box blurs, lighting and displacement are per pixel; a convolution
/// takes a multiply-add per kernel entry (its `order` is unbounded, a
/// 1000 × 1000 kernel fits in 8 MiB) — a kernel whose entries do not match
/// its order is a pass-through in `filtra`, so its length is the cost.
fn primitive_cost(primitive: &Primitive<Group>) -> u64 {
    let units = |n: u64, unit: u64| n.div_ceil(unit).max(1);
    match primitive {
        Primitive::ConvolveMatrix(c) => units(c.kernel.len() as u64, CONVOLVE_UNIT),
        Primitive::Turbulence(t) => units(t.num_octaves.clamp(1, 24) as u64, OCTAVES_UNIT),
        _ => 1,
    }
}

#[cfg(test)]
mod tests;
