use super::*;

const JPEG: &[u8] = b"\xFF\xD8\xFF\xE0\0\x10JFIF";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
const TIFF_LE: &[u8] = b"II*\0\x08\0\0\0\x10\0";
const TIFF_BE: &[u8] = b"MM\0*\0\0\0\x08\0\x10";
const BIGTIFF_LE: &[u8] = b"II+\0\x08\0\0\0\x10\0\0\0\0\0\0\0";
const BIGTIFF_BE: &[u8] = b"MM\0+\0\x08\0\0\0\0\0\0\0\0\0\x10";
const CR2: &[u8] = b"II*\0\x10\0\0\0CR\x02\0";
const ZIP: &[u8] = b"PK\x03\x04\x14\0\0\0";
const OLE: &[u8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1\0\0";

/// An ISO-BMFF `ftyp` box with `major` and `compatible` brands.
fn ftyp(major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
    let size = 16 + 4 * compatible.len() as u32;
    let mut out = size.to_be_bytes().to_vec();
    out.extend_from_slice(b"ftyp");
    out.extend_from_slice(major);
    out.extend_from_slice(&[0, 0, 0, 0]);
    for b in compatible {
        out.extend_from_slice(*b);
    }
    out.extend_from_slice(b"\0\0\0\x08free");
    out
}

fn bmp() -> Vec<u8> {
    let mut out = b"BM".to_vec();
    out.extend_from_slice(&[0; 12]);
    out.extend_from_slice(&40u32.to_le_bytes());
    out
}

/// A whole file's size: the header is all of it.
fn len(header: &[u8]) -> u64 {
    header.len() as u64
}

fn check(cases: &[(&str, &[u8], &str)]) {
    for (name, header, want) in cases {
        assert_eq!(
            detect(name, header, len(header)),
            *want,
            "{name} {header:02x?}"
        );
    }
}

#[test]
fn specific_magic_bytes_win_over_any_name() {
    let bmp = bmp();
    check(&[
        ("photo.jpg", JPEG, "image/jpeg"),
        ("foo.txt", JPEG, "image/jpeg"),
        ("noext", JPEG, "image/jpeg"),
        ("scan.dat", PNG, "image/png"),
        ("a.jpg", PNG, "image/png"),
        ("x.png", b"GIF89a\x01\0", "image/gif"),
        ("x", b"GIF87a\x01\0", "image/gif"),
        ("x.jpg", &bmp, "image/bmp"),
        ("x.gif", b"RIFF\x10\0\0\0WEBPVP8 ", "image/webp"),
        ("report.docx", b"%PDF-1.7\n", "application/pdf"),
        ("a.mp3", b"fLaC\0\0\0\x22", "audio/flac"),
        ("a.mp2", b"\xFF\xFD\x90\x04", "audio/mpeg"),
        ("a.mp3", b"\xFF\xFA\x90\x04", "audio/mpeg"),
        ("a.txt", b"BZh91AY&SY\0", "application/x-bzip2"),
        (
            "empty.bz2",
            b"BZh9\x17\x72\x45\x38\x50\x90",
            "application/x-bzip2",
        ),
        ("x.png", b"\0\0\x01\0\x01\0\x10\x10\0\0", "image/x-icon"),
        ("a.zip", b"\x1F\x8B\x08\0", "application/gzip"),
        ("a", b"\x7FELF\x02\x01", "application/x-executable"),
    ]);
}

#[test]
fn weak_signatures_are_not_enough() {
    check(&[
        ("log", b"BMW 320d service log, 2026-01-01", OCTET_STREAM),
        ("note.txt", b"BMW 320d", "text/plain"),
        ("BM", b"BM", OCTET_STREAM),
        ("gift", b"GIFT list", OCTET_STREAM),
        ("x.txt", b"PK is a nice name", "text/plain"),
        ("x.txt", b"%PDF", "text/plain"),
        ("notes.txt", b"ID3 tags of the album", "text/plain"),
        ("notes.txt", b"ID3\x04\0\0\x80\0\0\0", "text/plain"),
        ("notes.txt", b"BZh, said the bee", "text/plain"),
        ("notes.txt", b"BZh9 and more text", "text/plain"),
        ("x", b"\0\0\x01\0\0\0\x10\x10\0\0", OCTET_STREAM),
        ("x", b"\0\0\x01\0\x01\0\x10\x10\0\x05", OCTET_STREAM),
    ]);
}

#[test]
fn an_ftyp_box_of_256_bytes_is_not_an_icon() {
    let mut mp4 = ftyp(b"mp42", &[b"mp42", b"isom"]);
    mp4[0..4].copy_from_slice(&256u32.to_be_bytes());
    check(&[("clip.mp4", &mp4, "video/mp4"), ("clip", &mp4, "video/mp4")]);
}

#[test]
fn tiff_is_refined_to_raw_by_bytes_then_by_name() {
    for header in [TIFF_LE, TIFF_BE, BIGTIFF_LE, BIGTIFF_BE] {
        check(&[
            ("t.tiff", header, "image/tiff"),
            ("t.TIF", header, "image/tiff"),
            ("noext", header, "image/tiff"),
            ("scan.dat", header, "image/tiff"),
            ("photo.jpg", header, "image/tiff"),
            ("x.NEF", header, "image/x-nikon-nef"),
            ("x.nrw", header, "image/x-nikon-nrw"),
            ("x.dng", header, "image/x-adobe-dng"),
            ("x.arw", header, "image/x-sony-arw"),
            ("x.pef", header, "image/x-pentax-pef"),
            ("x.3fr", header, "image/x-hasselblad-3fr"),
            ("x.iiq", header, "image/x-phaseone-iiq"),
            ("x.srw", header, "image/x-samsung-srw"),
            ("x.cr2", header, "image/x-canon-cr2"),
        ]);
    }
    check(&[
        ("img_0001.cr2", CR2, "image/x-canon-cr2"),
        ("renamed.tiff", CR2, "image/x-canon-cr2"),
        ("noext", CR2, "image/x-canon-cr2"),
        ("p.tiff", b"IIRO\x08\0\0\0", "image/x-olympus-orf"),
        ("p", b"MMOR\0\0\0\x08", "image/x-olympus-orf"),
        ("p.tif", b"IIU\0\x08\0\0\0", "image/x-panasonic-rw2"),
    ]);
}

#[test]
fn iso_bmff_goes_by_its_brand_whatever_the_name() {
    let heic = ftyp(b"heic", &[b"mif1", b"heic"]);
    let heif_with_heic = ftyp(b"mif1", &[b"mif1", b"heic"]);
    let heif = ftyp(b"mif1", &[b"mif1", b"miaf"]);
    let avif = ftyp(b"avif", &[b"avif", b"mif1", b"miaf"]);
    let mp4 = ftyp(b"isom", &[b"isom", b"iso2", b"avc1", b"mp41"]);
    let plain_isom = ftyp(b"isom", &[b"isom"]);
    let m4a = ftyp(b"M4A ", &[b"M4A ", b"mp42", b"isom"]);
    let mov = ftyp(b"qt  ", &[b"qt  "]);
    let gp = ftyp(b"3gp5", &[b"3gp5", b"isom"]);
    let unknown = ftyp(b"zzzz", &[b"zzzz"]);
    check(&[
        ("IMG_1.HEIC", &heic, "image/heic"),
        ("clip.mp4", &heic, "image/heic"),
        ("x.mov", &heif_with_heic, "image/heic"),
        ("x.heic", &heif, "image/heif"),
        ("x.png", &avif, "image/avif"),
        ("x.mp4", &mp4, "video/mp4"),
        ("x.heic", &mp4, "video/mp4"),
        ("x.m4a", &plain_isom, "video/mp4"),
        ("song.mp4", &m4a, "audio/mp4"),
        ("x.mp4", &mov, "video/quicktime"),
        ("x.mp4", &gp, "video/3gpp"),
        ("odd.mov", &unknown, "video/quicktime"),
        ("odd.cr3", &unknown, "image/x-canon-cr3"),
        ("odd.jpg", &unknown, OCTET_STREAM),
        ("odd.png", &unknown, OCTET_STREAM),
        ("odd.txt", &unknown, OCTET_STREAM),
        ("odd", &unknown, OCTET_STREAM),
        (
            "IMG_1.CR3",
            &ftyp(b"crx ", &[b"crx ", b"isom"]),
            "image/x-canon-cr3",
        ),
        (
            "IMG_1.mp4",
            &ftyp(b"crx ", &[b"crx ", b"isom"]),
            "image/x-canon-cr3",
        ),
    ]);
}

#[test]
fn an_unknown_brand_takes_a_signatureless_media_extension() {
    let unknown = ftyp(b"zzzz", &[b"zzzz"]);
    check(&[
        ("odd.jp2", &unknown, "image/jp2"),
        ("odd.mpg", &unknown, "video/mpeg"),
        ("odd.mp3", &unknown, "audio/mpeg"),
        ("odd.m4v", &unknown, "video/x-m4v"),
        // A format with a signature of its own is never inside the box.
        ("odd.jpg", &unknown, OCTET_STREAM),
        ("odd.mkv", &unknown, OCTET_STREAM),
        ("odd.nef", &unknown, OCTET_STREAM),
        ("odd.zip", &unknown, OCTET_STREAM),
        ("odd.json", &unknown, OCTET_STREAM),
    ]);
}

#[test]
fn old_quicktime_atoms_take_an_iso_bmff_extension_only() {
    let wide = b"\0\0\0\x08wide\0\x01\0\0mdat";
    let moov = b"\0\0\x01\0moov\0\0\0\x6cmvhd";
    check(&[
        ("old.mov", wide, "video/quicktime"),
        ("old.mp4", moov, "video/mp4"),
        ("old.jpg", wide, OCTET_STREAM),
        ("old", moov, OCTET_STREAM),
        // Text never starts with NUL, so a word at offset 4 is no atom.
        ("ad.txt", b"Get free stuff", "text/plain"),
        ("ad.txt", b"The wide sea", "text/plain"),
    ]);
}

#[test]
fn containers_take_a_family_extension_only() {
    check(&[
        (
            "a.docx",
            ZIP,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        ("a.ODT", ZIP, "application/vnd.oasis.opendocument.text"),
        (
            "m.docm",
            ZIP,
            "application/vnd.ms-word.document.macroEnabled.12",
        ),
        (
            "m.xlsm",
            ZIP,
            "application/vnd.ms-excel.sheet.macroEnabled.12",
        ),
        (
            "m.pptm",
            ZIP,
            "application/vnd.ms-powerpoint.presentation.macroEnabled.12",
        ),
        (
            "t.dotx",
            ZIP,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.template",
        ),
        (
            "t.xltx",
            ZIP,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.template",
        ),
        (
            "t.potx",
            ZIP,
            "application/vnd.openxmlformats-officedocument.presentationml.template",
        ),
        (
            "s.ppsx",
            ZIP,
            "application/vnd.openxmlformats-officedocument.presentationml.slideshow",
        ),
        (
            "t.ott",
            ZIP,
            "application/vnd.oasis.opendocument.text-template",
        ),
        (
            "t.ots",
            ZIP,
            "application/vnd.oasis.opendocument.spreadsheet-template",
        ),
        (
            "t.otp",
            ZIP,
            "application/vnd.oasis.opendocument.presentation-template",
        ),
        ("c.cbz", ZIP, "application/vnd.comicbook+zip"),
        ("p.pages", ZIP, "application/vnd.apple.pages"),
        ("n.numbers", ZIP, "application/vnd.apple.numbers"),
        ("k.key", ZIP, "application/zip"),
        ("b.epub", ZIP, "application/epub+zip"),
        ("c.jar", ZIP, "application/java-archive"),
        ("a.zip", ZIP, "application/zip"),
        ("a.jpg", ZIP, "application/zip"),
        ("noext", ZIP, "application/zip"),
        ("empty.zip", b"PK\x05\x06\0\0", "application/zip"),
        ("a.xls", OLE, "application/vnd.ms-excel"),
        ("a.doc", OLE, "application/msword"),
        ("a.txt", OLE, "application/x-ole-storage"),
        ("a.wav", b"RIFF\x10\0\0\0WAVEfmt ", "audio/wav"),
        ("a.wav", b"RF64\xFF\xFF\xFF\xFFWAVEds64", "audio/wav"),
        ("a.wav", b"RIFX\0\0\0\x10WAVEfmt ", "audio/wav"),
        ("a.avi", b"RIFX\0\0\0\x10AVI LIST", "video/x-msvideo"),
        ("a.flac", b"ID3\x04\0\0\0\0\x01\x7F", "audio/flac"),
        ("a.aac", b"ID3\x04\0\0\0\0\x01\x7F", "audio/aac"),
        ("a.mp3", b"ID3\x04\0\0\0\0\x01\x7F", "audio/mpeg"),
        ("a.ogg", b"ID3\x04\0\0\0\0\x01\x7F", "audio/mpeg"),
        ("noext", b"ID3\x03\0\0\0\0\x01\x7F", "audio/mpeg"),
        ("a.webp", b"RIFF\x10\0\0\0AVI LIST", "video/x-msvideo"),
        ("a.ogv", b"OggS\0\x02", "video/ogg"),
        ("a.mp4", b"OggS\0\x02", "audio/ogg"),
        ("a.mkv", b"\x1A\x45\xDF\xA3\x42\x82\x84webm", "video/webm"),
        (
            "a.mka",
            b"\x1A\x45\xDF\xA3\x42\x82\x88matroska",
            "audio/x-matroska",
        ),
        (
            "a.mp4",
            b"\x1A\x45\xDF\xA3\x42\x82\x88matroska",
            "video/x-matroska",
        ),
    ]);
}

#[test]
fn unrecognised_bytes_leave_only_a_signatureless_name_to_decide() {
    check(&[
        ("readme.md", b"# title", "text/markdown"),
        ("data.json", b"{\"a\":1}", "application/json"),
        ("code.rs", b"fn main() {}", "text/x-rust"),
        ("logo.svg", b"<svg xmlns=", "image/svg+xml"),
        ("people.vcf", b"BEGIN:VCARD", "text/x-vcard"),
        ("events.ics", b"BEGIN:VCALENDAR", "text/calendar"),
        ("utf16.txt", b"\xFF\xFEh\0i\0", "text/plain"),
        ("noext", b"plain text", OCTET_STREAM),
        ("x.unknownext", b"\0\0\0", OCTET_STREAM),
    ]);
}

#[test]
fn a_name_never_claims_a_format_its_magic_bytes_are_missing_from() {
    let names = [
        "fake.jpg",
        "fake.JPEG",
        "f.png",
        "f.gif",
        "f.webp",
        "f.bmp",
        "f.ico",
        "f.tif",
        "f.tiff",
        "f.nef",
        "f.cr2",
        "f.dng",
        "f.3fr",
        "f.orf",
        "f.rw2",
        "f.heic",
        "f.avif",
        "f.cr3",
        "f.mp4",
        "f.mov",
        "f.m4a",
        "f.zip",
        "f.docx",
        "f.epub",
        "f.doc",
        "f.xls",
        "f.wav",
        "f.avi",
        "f.mkv",
        "f.webm",
        "f.ogg",
        "f.flac",
        "f.rar",
        "f.gz",
        "f.bz2",
        "f.xz",
        "f.7z",
        "f.wasm",
        "f.svg",
        "f.stl",
    ];
    for name in names {
        for header in [&b"plain text"[..], b""] {
            assert_eq!(
                detect(name, header, len(header)),
                OCTET_STREAM,
                "{name} {header:02x?}"
            );
        }
    }
}

#[test]
fn a_signature_that_may_follow_leading_bytes_leaves_the_name_to_decide() {
    check(&[
        ("a.pdf", b"\r\n\0junk%PDF-1.4", "application/pdf"),
        ("a.mp3", b"\0\0\0\0\xFF\xFB\x90\x04", "audio/mpeg"),
        ("layer1.mp3", b"\xFF\xFF\x90\x04", "audio/mpeg"),
        ("a.txt", b"\r\n\0junk%PDF-1.4", "text/plain"),
    ]);
}

#[test]
fn an_empty_file_has_no_signature_to_claim() {
    check(&[
        ("empty.txt", b"", "text/plain"),
        ("empty.jpg", b"", OCTET_STREAM),
        ("empty", b"", OCTET_STREAM),
        ("dir/sub.d/empty", b"", OCTET_STREAM),
    ]);
}

#[test]
fn an_unread_file_is_shown_with_its_name_hint() {
    use crate::entity::entry::EntryType::{Directory, File};
    let shown = |stored: Option<&str>, name, kind| display_type(stored.map(Into::into), name, kind);
    for (stored, name, want) in [
        (Some("image/jpeg"), "a.txt", "image/jpeg"),
        (Some(OCTET_STREAM), "fake.jpg", OCTET_STREAM),
        (None, "a.TXT", "text/plain"),
        (None, "foto.JPG", "image/jpeg"),
        (None, "raw.3fr", "image/x-hasselblad-3fr"),
        (None, "clip.mp4", "video/mp4"),
        (None, "dir.d/noext", OCTET_STREAM),
    ] {
        assert_eq!(shown(stored, name, File).as_deref(), Some(want), "{name}");
    }
    assert_eq!(shown(None, "d.jpg", Directory), None);
}

#[test]
fn a_name_hint_is_never_a_detection() {
    // `detect` with no bytes is what a write stores for the same names.
    assert_eq!(detect("foto.jpg", b"", 0), OCTET_STREAM);
    assert_eq!(detect("clip.mp4", b"text", 4), OCTET_STREAM);
}
