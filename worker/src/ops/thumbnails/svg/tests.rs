use std::fmt::Write as _;
use std::time::Instant;

use super::*;

fn far() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

/// `svg` rendered with a 1280 px long edge (a limit error panics).
fn draw(svg: &str) -> Option<RgbaImage> {
    rasterize(svg.as_bytes().to_vec(), 1280)
        .expect("no limit hit")
        .map(|image| image.to_rgba8())
}

fn refused(svg: &str) -> OpError {
    rasterize(svg.as_bytes().to_vec(), 1280).expect_err("over a limit")
}

fn blank(image: &RgbaImage) -> bool {
    image.pixels().all(|p| p.0[3] == 0)
}

#[test]
fn a_drawing_is_scaled_to_the_long_edge_with_its_aspect() {
    let image = draw(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100">
             <rect width="200" height="100" fill="#ff0000"/></svg>"##,
    )
    .expect("an image");
    assert_eq!(image.dimensions(), (1280, 640));
    assert_eq!(image.get_pixel(640, 320).0, [255, 0, 0, 255]);

    // A 24 px icon is vector art: drawn at the thumbnail size too.
    let icon = draw(r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="12"/>"#)
        .expect("an image");
    assert_eq!(icon.dimensions(), (1280, 640));
}

#[test]
fn a_huge_declared_canvas_is_drawn_at_the_thumbnail_size() {
    let started = Instant::now();
    let image = draw(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="900000000" height="1">
             <rect width="900000000" height="1" fill="#00ff00"/></svg>"##,
    )
    .expect("an image");
    assert_eq!(image.dimensions(), (1280, 1));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn nothing_outside_the_file_is_loaded() {
    let icon = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../frontend/public/icons/file.svg"
    );
    let mut png = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 255, 255])))
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("png");
    use base64::Engine as _;
    let data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    );
    for href in [
        icon,
        "http://127.0.0.1:9/x.png",
        "file:///etc/passwd",
        &data_url,
    ] {
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"
                    viewBox="0 0 10 10">
                 <image xlink:href="{href}" width="10" height="10"/>
                 <filter id="f"><feImage href="{href}"/></filter>
                 <rect width="10" height="10" filter="url(#f)"/></svg>"#
        );
        assert!(blank(&draw(&svg).expect("an image")), "{href} was drawn");
    }

    // The same markup does draw the local file with usvg's default
    // resolvers: the sandbox, not a broken test, keeps it out.
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
             <image href="{icon}" width="24" height="24"/></svg>"#
    );
    let tree =
        Tree::from_str(&svg, &usvg::Options::default(), &Resolvers::default()).expect("parse");
    let mut pixmap = Pixmap::new(96, 96).expect("pixmap");
    resvg::render(&tree, Transform::from_scale(4.0, 4.0), &mut pixmap.as_mut());
    assert!(pixmap.pixels().iter().any(|p| p.alpha() > 0));
}

#[test]
fn text_is_not_drawn() {
    let image = draw(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 20">
             <text x="0" y="15" font-size="20" fill="black">Hello</text></svg>"#,
    )
    .expect("an image");
    assert!(blank(&image));
}

#[test]
fn deep_nesting_is_refused() {
    let depth = MAX_DEPTH as usize + 10;
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1">{}<rect/>{}</svg>"#,
        "<g>".repeat(depth),
        "</g>".repeat(depth)
    );
    let err = refused(&svg);
    assert!(!err.retryable && err.message.contains("nested"), "{err}");
}

#[test]
fn a_use_bomb_is_refused_before_it_expands() {
    // Each level uses the one below ten times: 10^8 nodes expanded.
    let mut svg = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"
                width="10" height="10"><defs><rect id="l0" width="1" height="1"/>"#,
    );
    for level in 1..=8 {
        write!(svg, r#"<g id="l{level}">"#).expect("write");
        for _ in 0..10 {
            write!(svg, r##"<use xlink:href="#l{}"/>"##, level - 1).expect("write");
        }
        svg.push_str("</g>");
    }
    svg.push_str(r##"</defs><use xlink:href="#l8"/></svg>"##);
    let started = Instant::now();
    let err = refused(&svg);
    assert!(err.message.contains("<use>"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn nested_patterns_count_per_use() {
    // Each pattern fills ten rectangles with the one below: 10^7 draws.
    let mut svg = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><defs>
           <pattern id="p0" width="1" height="1"><rect width="1" height="1"/></pattern>"#,
    );
    for level in 1..=7 {
        write!(svg, r#"<pattern id="p{level}" width="1" height="1">"#).expect("write");
        for _ in 0..10 {
            write!(
                svg,
                r#"<rect width="1" height="1" fill="url(#p{})"/>"#,
                level - 1
            )
            .expect("write");
        }
        svg.push_str("</pattern>");
    }
    svg.push_str(r#"</defs><rect width="10" height="10" fill="url(#p7)"/></svg>"#);
    let err = refused(&svg);
    assert!(err.message.contains("rendered nodes"), "{err}");
}

#[test]
fn too_many_xml_nodes_are_refused() {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1">{}</svg>"#,
        "<rect/>".repeat(MAX_XML_NODES as usize)
    );
    let err = refused(&svg);
    assert!(err.message.contains("XML nodes"), "{err}");
}

#[test]
fn markup_that_is_no_drawable_svg_has_no_thumbnail() {
    for data in [
        &b"\xFF\xFEnot utf-8"[..],
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"",
        b"<html/>",
        b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"0\" height=\"0\"/>",
    ] {
        let out = rasterize(data.to_vec(), 1280).expect("no failure");
        assert!(out.is_none(), "{:?}", String::from_utf8_lossy(data));
    }
}

#[test]
fn a_render_past_its_deadline_stops() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 2 1">
                   <rect width="1" height="1" fill="#000"/></svg>"##;
    let past = Instant::now() - Duration::from_secs(1);
    let err = render(svg, 64, past).expect_err("too late");
    assert!(!err.retryable && err.message.contains("within"), "{err}");
}

/// An editor's drawing: everything inside one layer group, itself inside
/// a transformed group, with `count` large stroked circles.
fn layered(count: usize) -> String {
    let mut svg = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
           <g transform="translate(1 1)"><g id="layer1">"#,
    );
    for i in 0..count {
        write!(
            svg,
            r#"<circle cx="{}" cy="50" r="45" fill="none" stroke="red" stroke-width="7" stroke-dasharray="1 0.5"/>"#,
            50 + i % 3
        )
        .expect("write");
    }
    svg.push_str("</g></g></svg>");
    svg
}

#[test]
fn the_deadline_is_checked_inside_a_single_layer_group() {
    let svg = layered(200).into_bytes();
    let started = Instant::now();
    let whole = rasterize_within(svg.clone(), 512, Duration::from_secs(600));
    let full = started.elapsed();
    assert!(whole.expect("no limit hit").is_some());

    // The budget runs out early in the layer; `rasterize_within` returns
    // only once the render thread has ended, so the thread stopped soon
    // after, not after drawing the whole layer.
    let budget = full / 10;
    let started = Instant::now();
    let err = rasterize_within(svg, 512, budget).expect_err("over time");
    assert!(err.message.contains("within"), "{err}");
    assert!(
        started.elapsed() < full / 2,
        "stopped after {:?}, the whole drawing takes {full:?}",
        started.elapsed()
    );
}

#[test]
fn too_many_filter_primitives_are_refused() {
    let mut svg = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
           <filter id="f"><feGaussianBlur stdDeviation="2"/></filter>"#,
    );
    for _ in 0..=MAX_FILTER_COST {
        svg.push_str(r#"<rect width="10" height="10" filter="url(#f)"/>"#);
    }
    svg.push_str("</svg>");
    let err = refused(&svg);
    assert!(err.message.contains("filters costing"), "{err}");

    let few = svg.replacen(r#"<rect width="10" height="10" filter="url(#f)"/>"#, "", 2);
    let image = rasterize_within(few.into_bytes(), 32, Duration::from_secs(600));
    assert!(image.expect("within the limit").is_some());
}

/// A convolution with a large `order`, every entry present: one
/// primitive, but a multiply-add per entry and pixel — refused before
/// rendering, not run until the budget's next check.
#[test]
fn a_huge_convolution_kernel_is_refused_quickly() {
    let order = 1000;
    let kernel = "0 ".repeat(order * order);
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
           <filter id="f"><feConvolveMatrix order="{order}" kernelMatrix="{kernel}"/></filter>
           <rect width="10" height="10" filter="url(#f)"/></svg>"#
    );
    assert!(svg.len() as u64 <= MAX_SVG_BYTES);
    let started = Instant::now();
    let err = refused(&svg);
    assert!(err.message.contains("filters costing"), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );

    // A usual kernel, and the edge of the budget, still render.
    let small = |order: usize| {
        let kernel = "1 ".repeat(order * order);
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
               <filter id="f"><feConvolveMatrix order="{order}" kernelMatrix="{kernel}"/></filter>
               <rect width="10" height="10" filter="url(#f)"/></svg>"#
        )
    };
    for order in [3, 16] {
        let image = rasterize_within(small(order).into_bytes(), 32, Duration::from_secs(600));
        assert!(image.expect("within the limit").is_some(), "order {order}");
    }
    assert!(rasterize_within(small(17).into_bytes(), 32, Duration::from_secs(600)).is_err());
}

#[test]
fn primitive_costs_weigh_kernels_and_octaves() {
    use resvg::usvg::filtra_types::{ConvolveMatrix, Flood, Turbulence};
    let convolve = |n: usize| {
        primitive_cost(&Primitive::ConvolveMatrix(ConvolveMatrix {
            kernel: vec![1.0; n],
            ..ConvolveMatrix::default()
        }))
    };
    assert_eq!(convolve(0), 1);
    assert_eq!(convolve(9), 1);
    assert_eq!(convolve(10), 2);
    assert_eq!(convolve(1_000_000), 111_112);
    let turbulence = |num_octaves: i32| {
        primitive_cost(&Primitive::Turbulence(Turbulence {
            num_octaves,
            ..Turbulence::default()
        }))
    };
    assert_eq!(turbulence(-3), 1);
    assert_eq!(turbulence(8), 1);
    assert_eq!(turbulence(9), 2);
    assert_eq!(turbulence(1000), 3);
    assert_eq!(primitive_cost(&Primitive::Flood(Flood::default())), 1);
}

#[test]
fn node_by_node_drawing_matches_resvgs_own() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-5 -5 40 30">
        <rect x="2" y="3" width="10" height="5" fill="#123456"/>
        <g transform="translate(10 4) rotate(20)" opacity="0.5">
          <circle cx="5" cy="5" r="4" fill="#ff8800"/></g>
        <g transform="translate(3 2) scale(1.5)"><g transform="rotate(-10)">
          <rect x="1" y="9" width="6" height="3" fill="#3366ff"/>
          <g opacity="0.7"><circle cx="12" cy="10" r="2" fill="#aa00aa"/></g></g></g>
        <path d="M0 20 L30 25 L15 5 Z" fill="none" stroke="#00aa00" stroke-width="2"/>
      </svg>"##;
    let ours = render(svg.as_bytes(), 400, far())
        .expect("render")
        .expect("an image")
        .to_rgba8();
    let tree = parse(svg.as_bytes()).expect("parse").expect("a tree");
    let mut pixmap = Pixmap::new(400, 300).expect("pixmap");
    resvg::render(
        &tree,
        Transform::from_scale(10.0, 10.0),
        &mut pixmap.as_mut(),
    );
    assert_eq!(ours.into_raw(), pixmap.take_demultiplied());
}

/// `count` groups with filter `f` nested around `inner`, on a 10 × 10 view.
fn nested_filters(filter: &str, count: usize, inner: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
           <filter id="f">{filter}</filter>{}{inner}{}</svg>"#,
        r#"<g filter="url(#f)">"#.repeat(count),
        "</g>".repeat(count)
    )
}

#[test]
fn nested_filter_layers_around_a_huge_shape_are_refused_quickly() {
    // Each layer may span 5 × 5 canvases, and all of them live at once.
    let svg = nested_filters(
        r#"<feOffset dx="1"/>"#,
        MAX_FILTER_COST as usize,
        r#"<rect x="-100" y="-100" width="300" height="300"/>"#,
    );
    let started = Instant::now();
    let err = refused(&svg);
    assert!(!err.retryable && err.message.contains("layers"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_few_nested_filters_on_the_drawing_still_render() {
    let svg = nested_filters(
        r#"<feGaussianBlur stdDeviation="0.5"/>"#,
        3,
        r##"<rect width="10" height="10" fill="#ff0000"/>"##,
    );
    let image = draw(&svg).expect("an image");
    assert_eq!(image.dimensions(), (1280, 1280));
    assert!(!blank(&image));
}

#[test]
fn a_filter_holding_many_results_at_once_is_refused() {
    // Every flood stays alive until the merge reads it.
    let floods: String = (0..30)
        .map(|i| format!(r#"<feFlood flood-color="red" result="r{i}"/>"#))
        .collect();
    let nodes: String = (0..30)
        .map(|i| format!(r#"<feMergeNode in="r{i}"/>"#))
        .collect();
    let many = nested_filters(
        &format!("{floods}<feMerge>{nodes}</feMerge>"),
        1,
        r#"<rect width="10" height="10"/>"#,
    );
    let err = refused(&many);
    assert!(err.message.contains("layers"), "{err}");

    let few = nested_filters(
        r#"<feFlood flood-color="red" result="a"/><feOffset in="SourceGraphic" result="b"/>
           <feMerge><feMergeNode in="a"/><feMergeNode in="b"/></feMerge>"#,
        1,
        r#"<rect width="10" height="10"/>"#,
    );
    assert!(draw(&few).is_some_and(|image| !blank(&image)));
}

#[test]
fn a_filter_under_a_steep_skew_is_refused() {
    // The layer takes the skewed column's length: 57 times the canvas.
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <filter id="f"><feOffset dx="1"/></filter>
        <g transform="skewX(89)"><rect width="10" height="10" filter="url(#f)"/></g></svg>"#;
    let err = refused(svg);
    assert!(err.message.contains("layers"), "{err}");
}

#[test]
fn a_huge_pattern_tile_is_refused() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <pattern id="p" width="100000" height="100000" patternUnits="userSpaceOnUse">
          <rect width="1" height="1"/></pattern>
        <rect width="10" height="10" fill="url(#p)"/></svg>"#;
    let err = refused(svg);
    assert!(err.message.contains("layers"), "{err}");
}

#[test]
fn memory_counts_the_canvas_and_each_live_layer() {
    let tree = |svg: &str| parse(svg.as_bytes()).expect("parses").expect("an SVG tree");
    let scale = Transform::from_scale(128.0, 128.0);
    let canvas = 1280 * 1280 * 4;
    let plain = tree(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10"/></svg>"#,
    );
    assert_eq!(memory::peak_bytes(plain.root(), scale, 1280, 1280), canvas);
    let one = tree(&nested_filters(
        r#"<feOffset dx="1"/>"#,
        1,
        r#"<rect width="10" height="10"/>"#,
    ));
    let two = tree(&nested_filters(
        r#"<feOffset dx="1"/>"#,
        2,
        r#"<rect width="10" height="10"/>"#,
    ));
    let one = memory::peak_bytes(one.root(), scale, 1280, 1280);
    let two = memory::peak_bytes(two.root(), scale, 1280, 1280);
    // A layer of the filter region (120 % of the drawing per side) or more.
    assert!(one >= canvas + canvas * 144 / 100, "{one}");
    assert!(two > one, "{two} > {one}");
}

/// `x` holds 30 000 shapes and refers to `y`, which refers back to `x`:
/// walked from `x` first, `y` closes inside the open cycle, and its count
/// then lacks `x` — so it must not be reused for the outer `<use>`.
#[test]
fn a_use_cycle_does_not_hide_a_fan_out() {
    let cycle = |outer: usize| {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">
                 <defs><g id="x">{}<use xlink:href="#y"/></g>
                       <g id="y"><use xlink:href="#x"/></g></defs>{}</svg>"##,
            "<rect/>".repeat(30_000),
            r##"<use xlink:href="#y"/>"##.repeat(outer)
        )
    };
    let svg = cycle(3);
    let doc = roxmltree::Document::parse(&svg).expect("xml");
    let err = expansion::check(&doc).expect_err("over the node limit");
    assert!(err.message.contains("<use>"), "{err}");

    let svg = cycle(1);
    let doc = roxmltree::Document::parse(&svg).expect("xml");
    expansion::check(&doc).expect("within the node limit");
}
