//! Formats without a binary signature that [`super::detect`] still tells by
//! their content (#124): SVG markup and STL meshes. Their names alone never
//! claim them ([`SNIFFED`]): a `.svg` without SVG markup, or a `.stl` that is
//! neither an ASCII solid nor a size-consistent binary mesh, is no SVG or STL.

/// The types told only by the rules here.
pub(super) const SNIFFED: [&str; 2] = [SVG, STL];

const SVG: &str = "image/svg+xml";
const STL: &str = "model/stl";

/// SVG by its markup: after an optional BOM, whitespace, an XML declaration
/// or processing instructions, comments and a DOCTYPE, the first element is
/// `<svg` — the bytes decide, whatever the name. A prolog that runs past the
/// sniffed header (a long comment) leaves the `.svg` name to decide; a
/// prolog the whole file ends in, or another first element, is no SVG.
pub(super) fn svg(data: &[u8], ext: Option<&str>, size: u64) -> Option<&'static str> {
    if data.contains(&0) {
        return None;
    }
    match first_element(data)? {
        Element::Svg => Some(SVG),
        Element::Unseen if size > data.len() as u64 && ext == Some("svg") => Some(SVG),
        _ => None,
    }
}

enum Element {
    Svg,
    Other,
    /// The header ended in the prolog.
    Unseen,
}

/// The kind of the first element of markup `data`; `None` when `data` does
/// not start like markup at all.
fn first_element(data: &[u8]) -> Option<Element> {
    let mut rest = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    let mut markup = false;
    loop {
        rest = rest.trim_ascii_start();
        if rest.is_empty() {
            return markup.then_some(Element::Unseen);
        }
        if !rest.starts_with(b"<") {
            return None;
        }
        markup = true;
        let skip = if rest.starts_with(b"<?") {
            after(rest, b"?>")
        } else if rest.starts_with(b"<!--") {
            after(rest, b"-->")
        } else if rest.len() >= 9 && rest[..9].eq_ignore_ascii_case(b"<!DOCTYPE") {
            after_doctype(rest)
        } else {
            let name = &rest[1..];
            let svg = name.starts_with(b"svg")
                && name
                    .get(3)
                    .is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'));
            return Some(if svg { Element::Svg } else { Element::Other });
        };
        match skip {
            Some(at) => rest = &rest[at..],
            None => return Some(Element::Unseen),
        }
    }
}

/// The offset just past the first `end` in `data`.
fn after(data: &[u8], end: &[u8]) -> Option<usize> {
    data.windows(end.len())
        .position(|w| w == end)
        .map(|at| at + end.len())
}

/// The offset just past a DOCTYPE, its internal subset (`[…]`) included.
fn after_doctype(data: &[u8]) -> Option<usize> {
    let close = data.iter().position(|b| *b == b'>')?;
    match data[..close].iter().position(|b| *b == b'[') {
        Some(open) => {
            let end = open + after(&data[open..], b"]")?;
            Some(end + after(&data[end..], b">")?)
        }
        None => Some(close + 1),
    }
}

/// STL: an ASCII solid (`solid` then its first `facet` or `endsolid` within
/// the header — the bytes decide —, or just `solid` under a `.stl` name), or
/// a binary mesh under a `.stl` name, which has no signature: an 80-byte
/// header, the triangle count `n` (u32 LE) and exactly `n` 50-byte
/// triangles, so the file is `84 + 50n` bytes.
pub(super) fn stl(data: &[u8], ext: Option<&str>, size: u64) -> Option<&'static str> {
    let is_stl = ext == Some("stl");
    if is_stl
        && let Some(count) = data.get(80..84).and_then(|b| <[u8; 4]>::try_from(b).ok())
        && size == 84 + 50 * u64::from(u32::from_le_bytes(count))
    {
        return Some(STL);
    }
    let text = data.trim_ascii_start();
    let solid = text.len() >= 5
        && text[..5].eq_ignore_ascii_case(b"solid")
        && text.get(5).is_none_or(u8::is_ascii_whitespace)
        && !data.contains(&0);
    (solid && (is_stl || has_mesh_keyword(text))).then_some(STL)
}

/// Whether ASCII STL `text` names its first facet (`facet normal`) or its
/// end (`endsolid`).
fn has_mesh_keyword(text: &[u8]) -> bool {
    let words: Vec<Vec<u8>> = text
        .split(u8::is_ascii_whitespace)
        .filter(|w| !w.is_empty())
        .map(<[u8]>::to_ascii_lowercase)
        .collect();
    words
        .windows(2)
        .any(|w| w[0] == b"facet" && w[1] == b"normal")
        || words.iter().any(|w| w == b"endsolid")
}

#[cfg(test)]
mod tests;
