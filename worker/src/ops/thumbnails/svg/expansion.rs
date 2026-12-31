//! The `<use>` expansion of an SVG (#124), measured on the XML before
//! `usvg` copies anything: a few nested `<use>` fan-outs grow
//! exponentially.

use std::collections::HashMap;

use resvg::usvg::roxmltree;

use super::{MAX_DEPTH, MAX_RENDER_NODES, limit};
use crate::ops::OpError;

/// Refuse a document nested deeper than [`MAX_DEPTH`] or whose `<use>`
/// references expand to more than [`MAX_RENDER_NODES`] nodes — before
/// `usvg` copies them (a few nested `<use>` fan-outs grow exponentially).
pub(super) fn check(doc: &roxmltree::Document) -> Result<(), OpError> {
    let ids: HashMap<&str, roxmltree::Node> = doc
        .descendants()
        .filter_map(|n| n.attribute("id").map(|id| (id, n)))
        .collect();
    let mut walk = Expansion {
        ids,
        memo: HashMap::new(),
        open: HashMap::new(),
    };
    match walk.size(doc.root_element(), 0) {
        Some(sub) if sub.count <= MAX_RENDER_NODES => Ok(()),
        Some(_) => Err(limit(format!(
            "more than {MAX_RENDER_NODES} nodes once <use> is expanded"
        ))),
        None => Err(limit(format!("nested deeper than {MAX_DEPTH}"))),
    }
}

struct Expansion<'a, 'input> {
    ids: HashMap<&'a str, roxmltree::Node<'a, 'input>>,
    /// Complete subtrees: node count and height (levels below the node).
    memo: HashMap<roxmltree::NodeId, (u64, u32)>,
    /// Nodes being expanded, with their depth: a reference back to one is a
    /// cycle, which `usvg` drops.
    open: HashMap<roxmltree::NodeId, u32>,
}

/// A subtree as far as it was walked.
#[derive(Clone, Copy)]
struct Subtree {
    count: u64,
    height: u32,
    /// The shallowest depth of an open node the subtree referred back to
    /// (`u32::MAX`: none): until that node closes, the count is partial.
    cycle_at: u32,
}

impl<'a, 'input> Expansion<'a, 'input> {
    /// `node`'s subtree with its `<use>` targets expanded; `None` past
    /// [`MAX_DEPTH`] levels (references count as a level, as in `usvg`).
    /// Stops counting once past [`MAX_RENDER_NODES`]. A subtree is
    /// memoized only when complete — no limit hit and no reference back to
    /// a node still open above it, whose count would be partial elsewhere —
    /// and a memoized one is re-checked against the depth it is reached at.
    fn size(&mut self, node: roxmltree::Node<'a, 'input>, depth: u32) -> Option<Subtree> {
        if depth > MAX_DEPTH {
            return None;
        }
        if let Some(&(count, height)) = self.memo.get(&node.id()) {
            if depth.saturating_add(height) > MAX_DEPTH {
                return None;
            }
            return Some(Subtree {
                count,
                height,
                cycle_at: u32::MAX,
            });
        }
        if let Some(&at) = self.open.get(&node.id()) {
            return Some(Subtree {
                count: 0,
                height: 0,
                cycle_at: at,
            });
        }
        self.open.insert(node.id(), depth);
        let target = match node.tag_name().name() {
            "use" => href(node).and_then(|id| self.ids.get(id).copied()),
            _ => None,
        };
        let mut sub = Subtree {
            count: 1,
            height: 0,
            cycle_at: u32::MAX,
        };
        let children = node.children().filter(roxmltree::Node::is_element);
        for child in children.chain(target) {
            let Some(below) = self.size(child, depth + 1) else {
                self.open.remove(&node.id());
                return None;
            };
            sub.count = sub.count.saturating_add(below.count);
            sub.height = sub.height.max(below.height + 1);
            sub.cycle_at = sub.cycle_at.min(below.cycle_at);
            if sub.count > MAX_RENDER_NODES {
                break;
            }
        }
        self.open.remove(&node.id());
        // A reference back to this node itself is resolved now that it
        // closes; one to a node further up is not.
        if sub.cycle_at >= depth {
            sub.cycle_at = u32::MAX;
            if sub.count <= MAX_RENDER_NODES {
                self.memo.insert(node.id(), (sub.count, sub.height));
            }
        }
        Some(sub)
    }
}

/// The `#id` a `<use>` points at (`href` or `xlink:href`).
fn href<'a>(node: roxmltree::Node<'a, '_>) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name() == "href")
        .and_then(|a| a.value().strip_prefix('#'))
}
