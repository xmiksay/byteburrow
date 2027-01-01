use super::super::{OCTET_STREAM, SNIFF_LEN, detect};
use super::{STL, SVG};

/// `detect` of a whole file (`size` = the header's length).
fn whole(name: &str, data: &[u8]) -> &'static str {
    detect(name, data, data.len() as u64)
}

/// A binary STL: an 80-byte header, the count and `n` zeroed triangles.
fn binary_stl(header: &[u8], n: u32) -> Vec<u8> {
    let mut out = header.to_vec();
    out.resize(80, 0);
    out.extend_from_slice(&n.to_le_bytes());
    out.resize(84 + 50 * n as usize, 0);
    out
}

#[test]
fn svg_markup_decides_whatever_the_name() {
    for data in [
        &b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"[..],
        b"\xEF\xBB\xBF  <svg>",
        b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- Generator -->\n<svg\n width=\"1\">",
        b"<?xml version=\"1.0\"?><!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \
          \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\"><svg>",
        b"<!DOCTYPE svg [ <!ENTITY ns \"http://x\"> ]>\n<svg/>",
    ] {
        for name in ["logo.svg", "logo.txt", "noext", "drawing.xml"] {
            assert_eq!(
                whole(name, data),
                SVG,
                "{name} {:?}",
                String::from_utf8_lossy(data)
            );
        }
    }
}

#[test]
fn svg_is_never_claimed_without_its_element_seen() {
    // A long licence comment still fits the sniffed header.
    let mut data = b"<?xml version=\"1.0\"?>\n<!-- ".to_vec();
    data.resize(3000, b'x');
    data.extend_from_slice(b" -->\n<svg/>");
    assert_eq!(whole("licensed.svg", &data), SVG);

    // A prolog past the header of a longer file: the `<svg` is not seen,
    // the name does not stand in for it unless it says SVG and the file
    // starts as XML.
    let mut data = b"<?xml version=\"1.0\"?>\n<!-- ".to_vec();
    data.resize(SNIFF_LEN as usize, b'x');
    let size = 2 * SNIFF_LEN;
    assert_eq!(detect("big.xml", &data, size), "text/xml");
    assert_eq!(detect("big.txt", &data, size), "text/plain");
    // The whole file ended in the prolog: there is no SVG element.
    assert_eq!(
        detect("short.svg", b"<?xml version=\"1.0\"?>", 21),
        OCTET_STREAM
    );
}

#[test]
fn a_svg_name_without_svg_markup_is_no_svg() {
    for data in [
        &b"<html><svg></svg></html>"[..],
        b"<svgfoo/>",
        b"plain text <svg>",
        b"<?xml version=\"1.0\"?><feed/>",
        b"<svg\0binary",
        b"",
    ] {
        assert_eq!(
            whole("x.svg", data),
            OCTET_STREAM,
            "{:?}",
            String::from_utf8_lossy(data)
        );
    }
    assert_eq!(whole("page.html", b"<html><svg/></html>"), "text/html");
}

#[test]
fn an_ascii_solid_with_a_facet_is_stl_whatever_the_name() {
    let data = b"solid cube\n  facet normal 0 0 1\n    outer loop\n";
    for name in ["cube.stl", "cube.txt", "noext"] {
        assert_eq!(whole(name, data), STL, "{name}");
    }
    assert_eq!(whole("empty.txt", b"  SOLID x\nENDSOLID x\n"), STL);
    // `solid` alone is ordinary text unless the name says STL.
    assert_eq!(whole("notes.txt", b"solid evidence, no mesh"), "text/plain");
    assert_eq!(whole("part.stl", b"solid part\n"), STL);
    assert_eq!(whole("notes.txt", b"solidarity facet normal"), "text/plain");
}

#[test]
fn a_binary_stl_is_told_by_its_name_and_a_consistent_size() {
    for n in [0, 1, 12] {
        let data = binary_stl(b"Exported from a CAD tool", n);
        assert_eq!(whole("part.stl", &data), STL, "{n} triangles");
        assert_eq!(whole("PART.STL", &data), STL);
        assert_eq!(whole("part.bin", &data), OCTET_STREAM, "no name, no STL");
        // Padded (some exporters do) is a mesh — not an empty one —;
        // truncated is none.
        let padded = detect("part.stl", &data, data.len() as u64 + 1);
        assert_eq!(padded, if n == 0 { OCTET_STREAM } else { STL });
        assert_eq!(
            detect("part.stl", &data, data.len() as u64 - 1),
            OCTET_STREAM
        );
    }
    // A binary header starting with "solid" (some exporters write it).
    let data = binary_stl(b"solid \0\0\0", 3);
    assert_eq!(whole("part.stl", &data), STL);
    // Only the header is sniffed; the size comes from the file.
    let big = binary_stl(b"", 1000);
    assert_eq!(detect("big.stl", &big[..512], big.len() as u64), STL);
    assert_eq!(whole("short.stl", &[0; 83]), OCTET_STREAM);
}

#[test]
fn magic_bytes_still_win_over_a_stl_name() {
    let mut jpeg = b"\xFF\xD8\xFF\xE0".to_vec();
    jpeg.resize(84 + 50, 0);
    assert_eq!(whole("x.stl", &jpeg), "image/jpeg");
}

#[test]
fn a_prefixed_root_bound_to_the_svg_namespace_is_svg() {
    for data in [
        &b"<svg:svg xmlns:svg=\"http://www.w3.org/2000/svg\" width=\"1\"/>"[..],
        b"<?xml version=\"1.0\"?>\n<s:svg\n  version=\"1.1\" xmlns:s = 'http://www.w3.org/2000/svg'>",
    ] {
        for name in ["a.svg", "a.xml", "noext"] {
            assert_eq!(whole(name, data), SVG, "{name} {:?}", String::from_utf8_lossy(data));
        }
    }
    for data in [
        // Bound elsewhere, bound under another prefix, or not bound at all.
        &b"<x:svg xmlns:x=\"urn:other\"/>"[..],
        b"<x:svg xmlns:y=\"http://www.w3.org/2000/svg\"/>",
        b"<x:svg xmlns:xx=\"http://www.w3.org/2000/svg\"/>",
        b"<x:svg data-xmlns:x=\"http://www.w3.org/2000/svg\"/>",
        b"<x:svg xmlns:x=\"http://www.w3.org/2000/svg/extra\"/>",
        b"<x:svg/>",
        b"<:svg xmlns:=\"http://www.w3.org/2000/svg\"/>",
        b"<x:svgz xmlns:x=\"http://www.w3.org/2000/svg\"/>",
    ] {
        assert_eq!(
            whole("x.svg", data),
            OCTET_STREAM,
            "{:?}",
            String::from_utf8_lossy(data)
        );
    }
}

#[test]
fn a_svg_whose_prolog_outruns_the_header_needs_its_name_and_an_xml_start() {
    let size = 2 * SNIFF_LEN;
    let long = |start: &[u8], fill: u8| {
        let mut data = start.to_vec();
        data.resize(SNIFF_LEN as usize, fill);
        data
    };
    for start in [
        &b"<?xml version=\"1.0\"?>\n<!-- "[..],
        b"\xEF\xBB\xBF\n<!-- licence ",
        b"<!DOCTYPE svg [ <!ENTITY a \"",
        b"<!doctype svg PUBLIC \"",
    ] {
        let data = long(start, b'x');
        assert_eq!(
            detect("big.svg", &data, size),
            SVG,
            "{:?}",
            String::from_utf8_lossy(start)
        );
        assert_eq!(detect("BIG.SVG", &data, size), SVG);
        assert_eq!(detect("big.bin", &data, size), OCTET_STREAM);
        // The whole file seen: it ends in its prolog, there is no SVG.
        assert_eq!(detect("short.svg", &data, data.len() as u64), OCTET_STREAM);
    }
    // A prefixed root whose namespace binding lies past the header.
    let data = long(b"<?xml version=\"1.0\"?><s:svg a=\"", b'x');
    assert_eq!(detect("big.svg", &data, size), SVG);
    // Other starts stay unclaimed whatever the name.
    for start in [&b"<!DOCTYPE html [ "[..], b"<?php ", b"plain "] {
        let data = long(start, b' ');
        assert_eq!(
            detect("big.svg", &data, size),
            OCTET_STREAM,
            "{:?}",
            String::from_utf8_lossy(start)
        );
    }
    // An element other than the root seen before the window ends.
    let data = long(b"<?xml version=\"1.0\"?><feed ", b' ');
    assert_eq!(detect("big.svg", &data, size), OCTET_STREAM);
}

#[test]
fn utf16_svg_markup_is_read_through_its_byte_order_mark() {
    let markup =
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
    let le: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(markup.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let be: Vec<u8> = [0xFE, 0xFF]
        .into_iter()
        .chain(markup.encode_utf16().flat_map(u16::to_be_bytes))
        .collect();
    for data in [&le, &be] {
        for name in ["logo.svg", "logo.xml", "noext"] {
            assert_eq!(whole(name, data), SVG, "{name}");
        }
    }
    // Another root in UTF-16 is no SVG; without a mark the NULs rule it out.
    let html: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain("<html/>".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    assert_ne!(whole("page.svg", &html), SVG);
    assert_ne!(whole("logo.svg", &le[2..]), SVG);
}

#[test]
fn binary_stl_padding_is_bounded() {
    let data = binary_stl(b"", 2);
    let len = data.len() as u64;
    // A little padding is a mesh, a lot is not.
    assert_eq!(detect("part.stl", &data, len + 4096), STL);
    assert_eq!(detect("part.stl", &data, len + 4097), OCTET_STREAM);
    assert_eq!(detect("part.stl", &data, len + 1_000_000), OCTET_STREAM);
    // Zeros at 80..84 of other data: an empty mesh only at exactly 84 bytes.
    let junk = vec![0x7F; 80]
        .into_iter()
        .chain([0; 4])
        .chain(vec![0x7F; 1000])
        .collect::<Vec<u8>>();
    assert_eq!(whole("junk.stl", &junk), OCTET_STREAM);
    assert_eq!(whole("empty.stl", &binary_stl(b"", 0)), STL);
}
