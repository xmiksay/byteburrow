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
//!   masks and filters are counted per use, and [`RENDER_BUDGET`] of render
//!   time — checked between the top-level elements, and the op gives up
//!   waiting after it. The canvas is the thumbnail itself: the drawing is
//!   scaled so its long edge is the largest thumbnail size, whatever size
//!   it declares.
//!
//! Markup that does not parse, or declares no usable size, is "no
//! thumbnail"; a file over a limit fails permanently, so `task.last_error`
//! says why.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use image::{DynamicImage, RgbaImage};
use resvg::tiny_skia::{Pixmap, Transform};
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
/// Longest render.
pub(crate) const RENDER_BUDGET: Duration = Duration::from_secs(15);
/// The render thread's stack: `usvg` and `resvg` recurse per nesting level
/// and reference.
const STACK_BYTES: usize = 64 * 1024 * 1024;

/// `data` rendered with its long edge `edge` pixels (aspect kept); `None`
/// when it is no renderable SVG. Runs on a thread of its own so a render
/// over [`RENDER_BUDGET`] is abandoned (and stops at its next check).
pub(crate) fn rasterize(data: Vec<u8>, edge: u32) -> Result<Option<DynamicImage>, OpError> {
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel(1);
    let flag = cancel.clone();
    std::thread::Builder::new()
        .name("svg-render".into())
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let deadline = Instant::now() + RENDER_BUDGET;
            let _ = tx.send(render(&data, edge, deadline, &flag));
        })
        .map_err(|e| OpError::retryable(format!("starting the SVG render thread: {e}")))?;
    match rx.recv_timeout(RENDER_BUDGET + Duration::from_secs(1)) {
        Ok(result) => result,
        Err(_) => {
            cancel.store(true, Ordering::Relaxed);
            Err(over_time())
        }
    }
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

fn render(
    data: &[u8],
    edge: u32,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<Option<DynamicImage>, OpError> {
    let Some(tree) = parse(data)? else {
        return Ok(None);
    };
    let cost = render_cost(tree.root(), &mut HashMap::new(), 0);
    if cost > MAX_RENDER_NODES {
        return Err(limit(format!(
            "more than {MAX_RENDER_NODES} rendered nodes"
        )));
    }
    let size = tree.size();
    let long = size.width().max(size.height());
    let side = |v: f32| ((v * edge as f32 / long).round() as u32).clamp(1, edge);
    let (w, h) = (side(size.width()), side(size.height()));
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return Ok(None);
    };
    let transform = Transform::from_scale(w as f32 / size.width(), h as f32 / size.height());
    for node in tree.root().children() {
        if cancel.load(Ordering::Relaxed) || Instant::now() > deadline {
            return Err(over_time());
        }
        // `render_node` draws a node at its bounding box's origin (for a
        // pixmap of its own); shifted back, each top-level node lands where
        // `resvg::render` puts it — with a deadline check in between.
        if let Some(bbox) = node.abs_layer_bounding_box() {
            let at = transform.pre_translate(bbox.x(), bbox.y());
            resvg::render_node(node, at, &mut pixmap.as_mut());
        }
    }
    let image = RgbaImage::from_raw(w, h, pixmap.take_demultiplied())
        .ok_or_else(|| OpError::permanent("the SVG canvas has an unexpected size"))?;
    Ok(Some(DynamicImage::ImageRgba8(image)))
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
    check_expansion(&doc)?;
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

/// Refuse a document nested deeper than [`MAX_DEPTH`] or whose `<use>`
/// references expand to more than [`MAX_RENDER_NODES`] nodes — before
/// `usvg` copies them (a few nested `<use>` fan-outs grow exponentially).
fn check_expansion(doc: &roxmltree::Document) -> Result<(), OpError> {
    let ids: HashMap<&str, roxmltree::Node> = doc
        .descendants()
        .filter_map(|n| n.attribute("id").map(|id| (id, n)))
        .collect();
    let mut walk = Expansion {
        ids,
        memo: HashMap::new(),
        open: HashSet::new(),
    };
    match walk.size(doc.root_element(), 0) {
        Some(n) if n <= MAX_RENDER_NODES => Ok(()),
        Some(_) => Err(limit(format!(
            "more than {MAX_RENDER_NODES} nodes once <use> is expanded"
        ))),
        None => Err(limit(format!("nested deeper than {MAX_DEPTH}"))),
    }
}

struct Expansion<'a, 'input> {
    ids: HashMap<&'a str, roxmltree::Node<'a, 'input>>,
    memo: HashMap<roxmltree::NodeId, u64>,
    /// Nodes being expanded: a reference back to one is a cycle, which
    /// `usvg` drops.
    open: HashSet<roxmltree::NodeId>,
}

impl<'a, 'input> Expansion<'a, 'input> {
    /// The node count of `node` with its `<use>` targets expanded; `None`
    /// past [`MAX_DEPTH`] levels (references count as a level, as in
    /// `usvg`).
    fn size(&mut self, node: roxmltree::Node<'a, 'input>, depth: u32) -> Option<u64> {
        if depth > MAX_DEPTH {
            return None;
        }
        if let Some(n) = self.memo.get(&node.id()) {
            return Some(*n);
        }
        if !self.open.insert(node.id()) {
            return Some(0);
        }
        let mut total: u64 = 1;
        for child in node.children().filter(roxmltree::Node::is_element) {
            total = total.saturating_add(self.size(child, depth + 1)?);
        }
        if node.tag_name().name() == "use"
            && let Some(target) = href(node).and_then(|id| self.ids.get(id).copied())
        {
            total = total.saturating_add(self.size(target, depth + 1)?);
        }
        self.open.remove(&node.id());
        self.memo.insert(node.id(), total);
        Some(total)
    }
}

/// The `#id` a `<use>` points at (`href` or `xlink:href`).
fn href<'a>(node: roxmltree::Node<'a, '_>) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name() == "href")
        .and_then(|a| a.value().strip_prefix('#'))
}

/// The nodes rendering `group` draws, each pattern, clip path, mask and
/// filter image counted per use. Shared ones are computed once (by
/// address), so the count is cheap however large it gets; saturates
/// instead of recursing past [`MAX_DEPTH`] levels of references.
fn render_cost(group: &Group, memo: &mut HashMap<*const Group, u64>, depth: u32) -> u64 {
    if depth > MAX_DEPTH {
        return u64::MAX;
    }
    if let Some(n) = memo.get(&std::ptr::from_ref(group)) {
        return *n;
    }
    let mut total: u64 = 0;
    for node in group.children() {
        total = total.saturating_add(1);
        if let Node::Group(child) = node {
            total = total.saturating_add(render_cost(child, memo, depth + 1));
        }
        node.subroots(|sub| total = total.saturating_add(render_cost(sub, memo, depth + 1)));
    }
    memo.insert(std::ptr::from_ref(group), total);
    total
}

#[cfg(test)]
mod tests;
