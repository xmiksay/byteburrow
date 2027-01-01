//! STL meshes (#124): parse an ASCII or binary STL and render it from a
//! fixed isometric view ([`raster`]). Pure Rust, no dependency.
//!
//! Every step is bounded before or while it runs, linear in its input
//! (the lesson of the dropped SVG renderer, #155): the content is capped
//! before it is fetched ([`StlLimits::max_bytes`]); a binary mesh's triangle
//! count comes from its header, checked against the file size before it is
//! compared with [`StlLimits::max_triangles`]; an ASCII mesh counts its
//! triangles while it is parsed and stops at the cap; rasterising spends at
//! most [`StlLimits::max_raster_pixels`] pixel tests (one per row a triangle
//! spans plus the row's pixels between its edges), checked before each
//! row; memory is the triangles plus one canvas and one depth buffer
//! at the largest thumbnail size. Over a limit the task fails permanently
//! (`task.last_error`, owner decision like #119); content that does not
//! parse as a mesh — truncated, malformed, NaN/infinite coordinates, a
//! degenerate shape that draws nothing — has no thumbnail.

use image::RgbaImage;

use super::super::OpError;

mod raster;

/// The content type rendered.
pub const STL_TYPE: &str = "model/stl";

/// One triangle: three vertices.
pub(crate) type Triangle = [[f32; 3]; 3];

/// The bounds of one STL render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StlLimits {
    /// Largest file fetched, in bytes.
    pub max_bytes: u64,
    /// Most triangles parsed.
    pub max_triangles: u64,
    /// Most pixel tests while rasterising: per triangle, one per row it
    /// spans plus the row's pixels between its edges, clipped to the canvas.
    pub max_raster_pixels: u64,
}

/// The worker's limits: 64 MiB (a binary mesh of ~1.3 M triangles), 1 M
/// triangles (36 MB of vertices) and 256 Mi pixel tests (~160 full
/// 1280 px canvases of overdraw; a bound on work, not a measured time —
/// three `f32` edge functions per test, so the worst case is several times
/// longer on an armv7 target than on x86).
pub(crate) const STL_LIMITS: StlLimits = StlLimits {
    max_bytes: 64 * 1024 * 1024,
    max_triangles: 1_000_000,
    max_raster_pixels: 1 << 28,
};

/// The trailing bytes a binary STL may carry past its triangles — core's
/// detection allows the same (`storage::content_type::sniff`).
const BINARY_PADDING: u64 = 4096;

/// The triangles of the STL `data`, refused over [`StlLimits::max_bytes`];
/// `None` when it is no mesh. The caller can drop `data` before drawing.
pub(crate) fn load(data: &[u8], limits: &StlLimits) -> Result<Option<Vec<Triangle>>, OpError> {
    if data.len() as u64 > limits.max_bytes {
        return Err(too_big(data.len() as u64, limits));
    }
    parse(data, limits)
}

/// `mesh` rendered on a canvas whose long edge is `edge`; `None` when it
/// draws nothing.
pub(crate) fn draw_mesh(
    mesh: &[Triangle],
    edge: u32,
    limits: &StlLimits,
) -> Result<Option<RgbaImage>, OpError> {
    raster::render(mesh, edge, limits.max_raster_pixels)
}

/// The triangles of an ASCII or binary STL; `None` when `data` is neither
/// or a coordinate is not finite.
fn parse(data: &[u8], limits: &StlLimits) -> Result<Option<Vec<Triangle>>, OpError> {
    if let Some(count) = binary_count(data) {
        if count > limits.max_triangles {
            return Err(too_many(limits));
        }
        return Ok(binary(data, count));
    }
    let text = data.trim_ascii_start();
    // `solid` and a space or the end, as core's detection requires.
    let solid = text.len() >= 5
        && text[..5].eq_ignore_ascii_case(b"solid")
        && text.get(5).is_none_or(u8::is_ascii_whitespace);
    if solid { ascii(text, limits) } else { Ok(None) }
}

/// The triangle count of a binary STL, when the file is exactly the size
/// it says (plus a little padding; an empty mesh exactly 84 bytes).
fn binary_count(data: &[u8]) -> Option<u64> {
    let count = u64::from(u32::from_le_bytes(data.get(80..84)?.try_into().ok()?));
    let mesh = 84 + 50 * count;
    let size = data.len() as u64;
    let fits = match count {
        0 => size == 84,
        _ => (mesh..=mesh + BINARY_PADDING).contains(&size),
    };
    fits.then_some(count)
}

/// `count` triangles from offset 84, 50 bytes each (normal, three vertices,
/// attribute); the stored normal is ignored. The caller checked the size.
fn binary(data: &[u8], count: u64) -> Option<Vec<Triangle>> {
    let count = usize::try_from(count).ok()?;
    let mut mesh = Vec::with_capacity(count);
    let (records, _) = data.get(84..)?.as_chunks::<50>();
    for record in records.iter().take(count) {
        let mut tri = [[0.0; 3]; 3];
        let (values, _) = record[12..48].as_chunks::<4>();
        for (i, value) in values.iter().enumerate() {
            tri[i / 3][i % 3] = finite(f32::from_le_bytes(*value))?;
        }
        mesh.push(tri);
    }
    Some(mesh)
}

/// The triangles of an ASCII solid: each `outer loop … endloop` holds
/// exactly three `vertex x y z`; every other word is skipped. The name after
/// `solid` is skipped ([`body_start`]), so it never reads as a keyword, and
/// so is the rest of an `endsolid` line (its name). A solid must end with
/// `endsolid` after its last loop — a file cut anywhere, also between
/// facets, is truncated.
fn ascii(text: &[u8], limits: &StlLimits) -> Result<Option<Vec<Triangle>>, OpError> {
    let mut words = text[body_start(text)..]
        .split(|&b| b == b'\n' || b == b'\r')
        .enumerate()
        .flat_map(|(line, words)| {
            words
                .split(u8::is_ascii_whitespace)
                .filter(|w| !w.is_empty())
                .map(move |word| (line, word))
        });
    // The `endsolid` line, whose name is never a keyword.
    let mut name_line = None;
    let mut mesh = Vec::new();
    let mut tri = [[0.0; 3]; 3];
    let mut vertices = 0;
    let mut ended = false;
    while let Some((line, word)) = words.next() {
        if name_line == Some(line) {
            continue;
        }
        if word.eq_ignore_ascii_case(b"vertex") {
            if vertices == 3 {
                return Ok(None);
            }
            for coordinate in &mut tri[vertices] {
                let Some(value) = words.next().and_then(|(_, w)| number(w)) else {
                    return Ok(None);
                };
                *coordinate = value;
            }
            vertices += 1;
        } else if word.eq_ignore_ascii_case(b"endloop") {
            if vertices != 3 {
                return Ok(None);
            }
            if mesh.len() as u64 == limits.max_triangles {
                return Err(too_many(limits));
            }
            mesh.push(tri);
            vertices = 0;
            ended = false;
        } else if word.eq_ignore_ascii_case(b"endsolid") {
            ended = vertices == 0;
            name_line = Some(line);
        }
    }
    Ok((ended && vertices == 0).then_some(mesh))
}

/// Where the body of ASCII solid `text` starts: past the `solid <name>`
/// line, or at its first `facet`/`endsolid` word when the solid is written
/// on that line (one line, or `\r` line ends).
fn body_start(text: &[u8]) -> usize {
    let line = text
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
        .map_or(text.len(), |end| end + 1);
    let mut at = 5;
    for word in text[5..line].split(u8::is_ascii_whitespace) {
        if word.eq_ignore_ascii_case(b"facet") || word.eq_ignore_ascii_case(b"endsolid") {
            return at;
        }
        at += word.len() + 1;
    }
    line
}

/// One finite ASCII coordinate.
fn number(word: &[u8]) -> Option<f32> {
    finite(std::str::from_utf8(word).ok()?.parse().ok()?)
}

fn finite(value: f32) -> Option<f32> {
    value.is_finite().then_some(value)
}

/// The failure of content over [`StlLimits::max_bytes`].
pub(crate) fn too_big(size: u64, limits: &StlLimits) -> OpError {
    OpError::permanent(format!(
        "the STL ({size} bytes) is over the worker's {} MiB limit",
        limits.max_bytes / (1024 * 1024)
    ))
}

fn too_many(limits: &StlLimits) -> OpError {
    OpError::permanent(format!(
        "the STL has more triangles than the worker's {}-triangle limit",
        limits.max_triangles
    ))
}

#[cfg(test)]
pub(crate) mod tests;
