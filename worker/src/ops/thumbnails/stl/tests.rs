use super::*;

/// Load and draw `data`, as the thumbnails op does.
fn render(data: &[u8], edge: u32, limits: &StlLimits) -> Result<Option<RgbaImage>, OpError> {
    match load(data, limits)? {
        Some(mesh) => draw_mesh(&mesh, edge, limits),
        None => Ok(None),
    }
}

/// The 12 triangles of the cube `[0, s]³` moved by `at`.
pub(crate) fn cube(s: f32, at: [f32; 3]) -> Vec<Triangle> {
    let v = |x: f32, y: f32, z: f32| [at[0] + x * s, at[1] + y * s, at[2] + z * s];
    let quads = [
        [v(0., 0., 0.), v(1., 0., 0.), v(1., 1., 0.), v(0., 1., 0.)],
        [v(0., 0., 1.), v(1., 0., 1.), v(1., 1., 1.), v(0., 1., 1.)],
        [v(0., 0., 0.), v(1., 0., 0.), v(1., 0., 1.), v(0., 0., 1.)],
        [v(0., 1., 0.), v(1., 1., 0.), v(1., 1., 1.), v(0., 1., 1.)],
        [v(0., 0., 0.), v(0., 1., 0.), v(0., 1., 1.), v(0., 0., 1.)],
        [v(1., 0., 0.), v(1., 1., 0.), v(1., 1., 1.), v(1., 0., 1.)],
    ];
    quads
        .iter()
        .flat_map(|[a, b, c, d]| [[*a, *b, *c], [*a, *c, *d]])
        .collect()
}

/// An ASCII STL of `mesh`.
pub(crate) fn ascii_stl(mesh: &[Triangle]) -> Vec<u8> {
    let mut out = String::from("solid test vertex name\n");
    for tri in mesh {
        out.push_str("  facet normal 0 0 0\n    outer loop\n");
        for [x, y, z] in tri {
            out.push_str(&format!("      vertex {x:e} {y:e} {z:e}\n"));
        }
        out.push_str("    endloop\n  endfacet\n");
    }
    out.push_str("endsolid test\n");
    out.into_bytes()
}

/// A binary STL of `mesh` under an 80-byte `header`.
pub(crate) fn binary_stl(header: &[u8], mesh: &[Triangle]) -> Vec<u8> {
    let mut out = header.to_vec();
    out.resize(80, b' ');
    out.extend_from_slice(&(mesh.len() as u32).to_le_bytes());
    for tri in mesh {
        out.extend_from_slice(&[0; 12]);
        for value in tri.iter().flatten() {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&[0; 2]);
    }
    out
}

fn draw(data: &[u8], edge: u32) -> Option<RgbaImage> {
    render(data, edge, &STL_LIMITS).expect("within the limits")
}

/// The bounding box of the opaque pixels, `(x0, y0, x1, y1)`.
fn opaque_box(image: &RgbaImage) -> (u32, u32, u32, u32) {
    let mut b = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, p) in image.enumerate_pixels() {
        if p[3] != 0 {
            b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
        }
    }
    assert!(b.0 <= b.2, "nothing drawn");
    b
}

fn opaque(image: &RgbaImage) -> usize {
    image.pixels().filter(|p| p[3] != 0).count()
}

#[test]
fn a_cube_is_drawn_fitted_centred_and_shaded_from_ascii_and_binary() {
    let mesh = cube(10.0, [-3.0, 4.0, 100.0]);
    let image = draw(&ascii_stl(&mesh), 128).expect("a cube");
    // The isometric cube is taller than wide: the height is the long edge.
    assert_eq!(image.height(), 128);
    assert!((100..128).contains(&image.width()), "{}", image.width());

    let (x0, y0, x1, y1) = opaque_box(&image);
    let centre = |lo: u32, hi: u32, len: u32| (f64::from(lo + hi + 1) - f64::from(len)).abs();
    assert!(centre(x0, x1, image.width()) <= 2.0, "{x0}..{x1}");
    assert!(centre(y0, y1, image.height()) <= 2.0, "{y0}..{y1}");
    assert!(y1 - y0 + 1 >= 118, "fitted: {y0}..{y1}");
    // Transparent around, three faces in three shades.
    assert_eq!(image.get_pixel(0, 0)[3], 0);
    let mut shades: Vec<_> = image.pixels().filter(|p| p[3] != 0).map(|p| p.0).collect();
    shades.sort_unstable();
    shades.dedup();
    assert_eq!(shades.len(), 3, "{shades:?}");

    // The same picture from a binary STL, also one whose header starts
    // like an ASCII solid.
    assert_eq!(
        draw(&binary_stl(b"binary", &mesh), 128),
        Some(image.clone())
    );
    assert_eq!(draw(&binary_stl(b"solid cube", &mesh), 128), Some(image));
}

#[test]
fn an_ascii_solid_on_one_line_or_with_cr_line_ends_is_drawn() {
    let mesh = cube(10.0, [0.0; 3]);
    let ascii = String::from_utf8(ascii_stl(&mesh)).expect("utf-8");
    let image = draw(ascii.as_bytes(), 64).expect("a cube");
    for (name, data) in [
        ("one line", ascii.replace('\n', " ")),
        ("cr line ends", ascii.replace('\n', "\r")),
        ("crlf line ends", ascii.replace('\n', "\r\n")),
        (
            "no name",
            ascii.replacen("solid test vertex name", "solid", 1),
        ),
        (
            "one line, no name",
            ascii
                .replacen("solid test vertex name", "solid", 1)
                .replace('\n', " "),
        ),
    ] {
        assert_eq!(draw(data.as_bytes(), 64).as_ref(), Some(&image), "{name}");
    }
}

#[test]
fn the_name_after_endsolid_is_never_a_keyword() {
    let mesh = cube(10.0, [0.0; 3]);
    let ascii = String::from_utf8(ascii_stl(&mesh)).expect("utf-8");
    let image = draw(ascii.as_bytes(), 64).expect("a cube");
    for name in [
        "vertex",
        "endloop",
        "vertex 1 2",
        "endsolid",
        "facet outer loop",
    ] {
        for line_end in ["\n", "\r", "\r\n"] {
            let data = ascii
                .replacen("endsolid test\n", &format!("endsolid {name}\n"), 1)
                .replace('\n', line_end);
            assert_eq!(
                draw(data.as_bytes(), 64).as_ref(),
                Some(&image),
                "{name:?} {line_end:?}"
            );
        }
    }
    // Only the `endsolid` line is skipped: a vertex after it opens a loop.
    let cut = ascii.replacen("endsolid test\n", "endsolid test\nvertex 1 2 3\n", 1);
    assert_eq!(draw(cut.as_bytes(), 64), None);
}

#[test]
fn giant_and_tiny_coordinates_are_fitted_like_any_other() {
    let unit = draw(&binary_stl(b"", &cube(1.0, [0.0; 3])), 128).expect("unit cube");
    for (s, at) in [(1e37, [-1e38, 2e38, 1e37]), (1e-30, [5e-30, 0.0, 0.0])] {
        let image = draw(&binary_stl(b"", &cube(s, at)), 128).expect("a cube");
        assert_eq!(image.dimensions(), unit.dimensions(), "{s}");
        let (a, b) = (opaque(&image) as f64, opaque(&unit) as f64);
        assert!((a - b).abs() / b < 0.02, "{s}: {a} vs {b}");
    }
}

#[test]
fn malformed_or_truncated_content_has_no_thumbnail() {
    let mesh = cube(1.0, [0.0; 3]);
    let ascii = String::from_utf8(ascii_stl(&mesh)).expect("utf-8");
    let full = binary_stl(b"", &mesh);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("text", b"hello world".to_vec()),
        ("empty solid", b"solid x\nendsolid x\n".to_vec()),
        (
            "ascii cut inside a loop",
            ascii.as_bytes()[..ascii.find("endloop").expect("a loop")].to_vec(),
        ),
        (
            "a word for a number",
            ascii.replacen("vertex 0e0", "vertex zero", 1).into_bytes(),
        ),
        (
            "four vertices in a loop",
            ascii
                .replacen("endloop", "vertex 1 1 1\n endloop", 1)
                .into_bytes(),
        ),
        (
            "two vertices in a loop",
            ascii
                .replacen("outer loop\n      vertex 0e0 0e0 0e0\n", "outer loop\n", 1)
                .into_bytes(),
        ),
        (
            "ascii cut between facets",
            ascii.as_bytes()[..ascii.find("endsolid").expect("the end")].to_vec(),
        ),
        (
            "ascii cut after the first facet",
            ascii.as_bytes()[..ascii.find("endfacet").expect("a facet") + 9].to_vec(),
        ),
        (
            "solid without a space",
            ascii.replacen("solid ", "solidx ", 1).into_bytes(),
        ),
        ("binary cut by a byte", full[..full.len() - 1].to_vec()),
        ("binary header only", full[..84].to_vec()),
    ];
    for (name, data) in cases {
        assert_eq!(draw(&data, 64), None, "{name}");
    }
    // An empty binary mesh is exactly 84 bytes: no triangles, nothing drawn.
    assert_eq!(draw(&binary_stl(b"", &[]), 64), None);
}

#[test]
fn nan_or_infinite_coordinates_have_no_thumbnail() {
    let mesh = cube(1.0, [0.0; 3]);
    let ascii = String::from_utf8(ascii_stl(&mesh)).expect("utf-8");
    for bad in ["NaN", "inf", "-infinity", "1e39"] {
        let data = ascii.replacen("vertex 1e0", &format!("vertex {bad}"), 1);
        assert_eq!(draw(data.as_bytes(), 64), None, "{bad}");
    }
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut broken = mesh.clone();
        broken[5][1][2] = bad;
        assert_eq!(draw(&binary_stl(b"", &broken), 64), None, "{bad}");
    }
}

#[test]
fn a_degenerate_shape_draws_nothing() {
    let point = vec![[[2.0, 2.0, 2.0]; 3]; 4];
    let line = vec![[[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [2.0, 2.0, 2.0]]; 3];
    // A segment along the view direction projects to one point.
    let on_axis = vec![[[0.0, 0.0, 0.0], [1.0, -1.0, 1.0], [2.0, -2.0, 2.0]]];
    for mesh in [point, line, on_axis] {
        assert_eq!(draw(&binary_stl(b"", &mesh), 64), None, "{mesh:?}");
    }
}

#[test]
fn a_header_count_the_size_does_not_back_is_no_mesh_and_allocates_nothing() {
    let mut data = binary_stl(b"", &cube(1.0, [0.0; 3]));
    data[80..84].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(parse(&data, &STL_LIMITS).expect("no limit hit"), None);
    // A little padding past the triangles is allowed, more is not.
    let mut padded = binary_stl(b"", &cube(1.0, [0.0; 3]));
    padded.resize(padded.len() + BINARY_PADDING as usize, 0);
    assert!(draw(&padded, 64).is_some());
    padded.push(0);
    assert_eq!(draw(&padded, 64), None);
}

fn tight(max_bytes: u64, max_triangles: u64, max_raster_pixels: u64) -> StlLimits {
    StlLimits {
        max_bytes,
        max_triangles,
        max_raster_pixels,
    }
}

#[test]
fn over_a_limit_fails_permanently() {
    let mesh = cube(1.0, [0.0; 3]);
    let permanent = |result: Result<Option<RgbaImage>, OpError>, what: &str| {
        let err = result.expect_err(what);
        assert!(
            !err.retryable && err.message.contains("limit"),
            "{what}: {err:?}"
        );
    };
    let binary = binary_stl(b"", &mesh);
    let ascii = ascii_stl(&mesh);
    let roomy = tight(u64::MAX, 12, u64::MAX);
    assert!(render(&binary, 64, &roomy).expect("12 fit").is_some());
    assert!(render(&ascii, 64, &roomy).expect("12 fit").is_some());

    // The binary count comes from the header, the ASCII one while parsing.
    let fewer = tight(u64::MAX, 11, u64::MAX);
    permanent(render(&binary, 64, &fewer), "binary triangles");
    permanent(render(&ascii, 64, &fewer), "ascii triangles");
    permanent(
        render(&binary, 64, &tight(binary.len() as u64 - 1, 12, u64::MAX)),
        "bytes",
    );
    permanent(render(&binary, 64, &tight(u64::MAX, 12, 100)), "pixels");
}

#[test]
fn many_tiny_or_huge_triangles_hit_the_limits_at_once() {
    // A header counting one triangle over the limit, backed by the real
    // size: refused from the header before one triangle is parsed.
    let count: u32 = 1_000_001;
    let mut data = vec![0; 84 + 50 * count as usize];
    data[80..84].copy_from_slice(&count.to_le_bytes());
    let err = parse(&data, &STL_LIMITS).expect_err("over the triangle limit");
    assert!(err.message.contains("triangle limit"), "{err:?}");

    // Huge overlapping triangles: the pixel budget stops the rasteriser
    // before it tests the pixels of the triangle that would exceed it.
    let huge = [[-1e6, -1e6, 0.0], [1e6, -1e6, 0.0], [0.0, 1e6, 1.0]];
    let mut mesh = cube(1.0, [0.0; 3]);
    mesh.extend(std::iter::repeat_n(huge, 100_000));
    let canvas = 128 * 128;
    let err = render(
        &binary_stl(b"", &mesh),
        128,
        &tight(u64::MAX, u64::MAX, 50 * canvas),
    )
    .expect_err("over the pixel budget");
    assert!(err.message.contains("rasterisation limit"), "{err:?}");
}

#[test]
fn a_fan_of_slivers_across_the_canvas_costs_what_it_covers() {
    // A flat square triangulated as a fan from one corner to 6000 points on
    // the two far edges, as CAD exporters do: long slivers whose bounding
    // boxes on the 1280 px canvas sum to about three times the pixel
    // budget, while they cover one square.
    let n = 3000;
    let far = |i: u32| {
        let t = i as f32 / n as f32;
        if t <= 1.0 {
            [1.0, t, 0.0]
        } else {
            [2.0 - t, 1.0, 0.0]
        }
    };
    let fan: Vec<Triangle> = (0..2 * n)
        .map(|i| [[0.0, 0.0, 0.0], far(i), far(i + 1)])
        .collect();
    let edge = 1280;
    let image = render(&binary_stl(b"", &fan), edge, &STL_LIMITS)
        .expect("within the pixel budget")
        .expect("a square");
    let square = [
        [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]],
        [[0.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]],
    ];
    let whole = draw(&binary_stl(b"", &square), edge).expect("a square");
    // No cracks between the slivers: the same pixels as the two-triangle square.
    let (a, b) = (opaque(&image) as f64, opaque(&whole) as f64);
    assert!((a - b).abs() / b < 0.001, "{a} vs {b}");
}
