use super::*;

const JPEG: &[u8] = b"\xFF\xD8\xFF\xE0\0\x10JFIF";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
const TIFF_LE: &[u8] = b"II*\0\x08\0\0\0\x10\0";
const TIFF_BE: &[u8] = b"MM\0*\0\0\0\x08\0\x10";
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

fn check(cases: &[(&str, &[u8], &str)]) {
    for (name, header, want) in cases {
        assert_eq!(detect(name, header), *want, "{name} {header:02x?}");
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
        ("a.flac", b"ID3\x04\0\0\0\0\x01\x7F", "audio/mpeg"),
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
    for header in [TIFF_LE, TIFF_BE] {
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
        ("odd.txt", &unknown, OCTET_STREAM),
        ("odd", &unknown, OCTET_STREAM),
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
fn unrecognised_bytes_leave_the_name_to_decide() {
    check(&[
        // An image name over non-image bytes stays an image type; the
        // worker completes such a thumbnails task without renditions.
        ("fake.jpg", b"plain text", "image/jpeg"),
        ("readme.md", b"# title", "text/markdown"),
        ("data.json", b"{\"a\":1}", "application/json"),
        ("code.rs", b"fn main() {}", "text/x-rust"),
        ("x.nef", b"", "image/x-nikon-nef"),
        ("x.3fr", b"", "image/x-hasselblad-3fr"),
        ("noext", b"plain text", OCTET_STREAM),
        ("x.unknownext", b"\0\0\0", OCTET_STREAM),
    ]);
}

#[test]
fn an_empty_file_goes_by_its_name() {
    check(&[
        ("empty.txt", b"", "text/plain"),
        ("empty.jpg", b"", "image/jpeg"),
        ("empty", b"", OCTET_STREAM),
        ("dir/sub.d/empty", b"", OCTET_STREAM),
    ]);
}

#[test]
fn listings_prefer_the_stored_type() {
    use crate::entity::entry::EntryType;
    assert_eq!(
        listed_content_type("a.txt", EntryType::File, Some("image/jpeg".into())).as_deref(),
        Some("image/jpeg")
    );
    assert_eq!(
        listed_content_type("a.txt", EntryType::File, None).as_deref(),
        Some("text/plain")
    );
    assert_eq!(
        listed_content_type("d.jpg", EntryType::Directory, None),
        None
    );
}
