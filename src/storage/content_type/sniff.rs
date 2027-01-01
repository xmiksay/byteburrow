//! Formats without a binary signature that [`super::detect`] still tells by
//! their content (#124): SVG markup and STL meshes. Their names alone never
//! claim them ([`SNIFFED`]): a `.svg` without SVG markup, or a `.stl` that is
//! neither an ASCII solid nor a binary mesh of the size its triangle count
//! says (a little padding allowed), is no SVG or STL.

/// The types told only by the rules here.
pub(super) const SNIFFED: [&str; 2] = [SVG, STL];

const SVG: &str = "image/svg+xml";
const STL: &str = "model/stl";

/// The SVG namespace a prefixed root element must be bound to.
const SVG_NS: &[u8] = b"http://www.w3.org/2000/svg";

/// SVG by its markup: after an optional BOM, whitespace, an XML declaration
/// or processing instructions, comments and a DOCTYPE, the first element is
/// `<svg`, or `<p:svg` with `xmlns:p` bound to the SVG namespace in its
/// start tag — the bytes decide, whatever the name. Another first element,
/// or a whole file that ends in the prolog, is no SVG.
///
/// A prolog that runs past the sniffed header ([`super::SNIFF_LEN`] of a
/// longer file) leaves the root unseen: that file is SVG only under a
/// `.svg` name and when it starts as XML does (`<?xml`, `<!--` or
/// `<!DOCTYPE svg`) — a `.svg` starting with anything else stays
/// unclaimed.
pub(super) fn svg(data: &[u8], ext: Option<&str>, size: u64) -> Option<&'static str> {
    let truncated = size > data.len() as u64;
    let decoded = utf16_as_utf8(data);
    let data = decoded.as_deref().unwrap_or(data);
    if data.contains(&0) {
        return None;
    }
    let is_svg = match root_element(data) {
        Root::Svg => true,
        Root::Other => false,
        Root::Unseen => truncated && ext == Some("svg") && starts_as_xml(data),
    };
    is_svg.then_some(SVG)
}

/// UTF-16 markup — a little- or big-endian byte-order mark — as UTF-8, so
/// the rules read it like any other; an odd trailing byte is dropped, an
/// unpaired surrogate becomes U+FFFD. `None` without such a mark.
fn utf16_as_utf8(data: &[u8]) -> Option<Vec<u8>> {
    let (little, body) = match data {
        [0xFF, 0xFE, body @ ..] => (true, body),
        [0xFE, 0xFF, body @ ..] => (false, body),
        _ => return None,
    };
    let units = body.as_chunks::<2>().0.iter().map(|&c| match little {
        true => u16::from_le_bytes(c),
        false => u16::from_be_bytes(c),
    });
    let text: String = char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    Some(text.into_bytes())
}

/// What the first element of markup says.
#[derive(Debug, PartialEq)]
enum Root {
    /// An SVG root.
    Svg,
    /// Not markup, or another first element.
    Other,
    /// The data ended before the root (or its namespace binding) was seen.
    Unseen,
}

/// [`Root`] of markup `data`.
fn root_element(data: &[u8]) -> Root {
    let mut rest = without_bom(data);
    loop {
        rest = rest.trim_ascii_start();
        if rest.is_empty() {
            return Root::Unseen;
        }
        if !rest.starts_with(b"<") {
            return Root::Other;
        }
        let skip = if rest.starts_with(b"<?") {
            after(rest, b"?>")
        } else if rest.starts_with(b"<!--") {
            after(rest, b"-->")
        } else if is_doctype(rest) {
            after_doctype(rest)
        } else if rest.starts_with(b"<!") && rest.len() < 9 {
            // A comment or DOCTYPE cut at the end of the data.
            return Root::Unseen;
        } else {
            return start_tag(&rest[1..]);
        };
        match skip {
            Some(at) => rest = &rest[at..],
            None => return Root::Unseen,
        }
    }
}

/// [`Root`] of the start tag `tag` (after its `<`): `svg`, or `p:svg`
/// whose `xmlns:p` is the SVG namespace.
fn start_tag(tag: &[u8]) -> Root {
    let end = tag
        .iter()
        .position(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'));
    let Some(end) = end else {
        return Root::Unseen;
    };
    let name = &tag[..end];
    if name == b"svg" {
        return Root::Svg;
    }
    let Some(prefix) = name.strip_suffix(b":svg").filter(|p| is_prefix(p)) else {
        return Root::Other;
    };
    let attrs = &tag[end..];
    let closed = attrs.iter().position(|b| *b == b'>');
    let attrs = &attrs[..closed.unwrap_or(attrs.len())];
    match (binds_svg_ns(attrs, prefix), closed) {
        (true, _) => Root::Svg,
        (false, Some(_)) => Root::Other,
        (false, None) => Root::Unseen,
    }
}

/// Whether `p` is a namespace prefix (an ASCII NCName).
fn is_prefix(p: &[u8]) -> bool {
    p.first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && p.iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Whether the attributes `attrs` bind `xmlns:prefix` to the SVG namespace.
fn binds_svg_ns(attrs: &[u8], prefix: &[u8]) -> bool {
    let mut name = b"xmlns:".to_vec();
    name.extend_from_slice(prefix);
    let mut rest = attrs;
    while let Some(at) = after(rest, &name) {
        let preceded = at > name.len() && rest[at - name.len() - 1].is_ascii_whitespace();
        rest = &rest[at..];
        let Some(value) = rest.trim_ascii_start().strip_prefix(b"=") else {
            continue;
        };
        let value = value.trim_ascii_start();
        let Some((&quote, value)) = value.split_first() else {
            return false;
        };
        if preceded
            && matches!(quote, b'"' | b'\'')
            && value.strip_prefix(SVG_NS).and_then(|v| v.first()) == Some(&quote)
        {
            return true;
        }
    }
    false
}

/// Whether `data` starts as an XML document does: `<?xml`, a comment or a
/// `<!DOCTYPE svg`.
fn starts_as_xml(data: &[u8]) -> bool {
    let data = without_bom(data).trim_ascii_start();
    data.starts_with(b"<?xml")
        || data.starts_with(b"<!--")
        || (is_doctype(data)
            && data[9..]
                .trim_ascii_start()
                .strip_prefix(b"svg")
                .is_some_and(|r| {
                    r.first()
                        .is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'[' | b'>'))
                }))
}

fn without_bom(data: &[u8]) -> &[u8] {
    data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data)
}

fn is_doctype(data: &[u8]) -> bool {
    data.len() >= 9 && data[..9].eq_ignore_ascii_case(b"<!DOCTYPE")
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
/// header, the triangle count `n` (u32 LE) and `n` 50-byte triangles, so
/// the file is `84 + 50n` bytes — plus at most [`STL_PADDING`] that some
/// exporters append; an empty mesh (`n` = 0) must be exactly 84 bytes, so
/// zeros at 80–83 of other data never make it a mesh.
pub(super) fn stl(data: &[u8], ext: Option<&str>, size: u64) -> Option<&'static str> {
    let is_stl = ext == Some("stl");
    if is_stl && let Some(count) = data.get(80..84).and_then(|b| <[u8; 4]>::try_from(b).ok()) {
        let mesh = 84 + 50 * u64::from(u32::from_le_bytes(count));
        let fits = match mesh == 84 {
            true => size == 84,
            false => (mesh..=mesh + STL_PADDING).contains(&size),
        };
        if fits {
            return Some(STL);
        }
    }
    let text = data.trim_ascii_start();
    let solid = text.len() >= 5
        && text[..5].eq_ignore_ascii_case(b"solid")
        && text.get(5).is_none_or(u8::is_ascii_whitespace)
        && !data.contains(&0);
    (solid && (is_stl || has_mesh_keyword(text))).then_some(STL)
}

/// The most trailing bytes a binary STL may carry past its triangles.
const STL_PADDING: u64 = 4096;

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
