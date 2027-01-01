//! Content-type detection (#119): one deterministic [`detect`] from a file's
//! name and its leading bytes, run once at write time and stored in
//! `entry.content_type`. Magic bytes decide the format *family*; the
//! extension may only refine within that family, never contradict it:
//!
//! 1. Bytes naming one specific format (JPEG, PNG, GIF, WebP, BMP, PDF, …)
//!    decide, whatever the name — a JPEG named `foo.txt` is `image/jpeg`.
//! 2. Container families are refined by their bytes first, then by an
//!    extension that belongs to the family: TIFF → camera RAW (CR2/ORF/RW2
//!    by bytes, `.nef`/`.dng`/`.arw`/… by name) else `image/tiff`;
//!    ISO-BMFF → by `ftyp` brand (a known brand is never overridden; an
//!    unknown one takes a signatureless audio/video/image extension);
//!    ZIP → office document/package by name, else `application/zip`; OLE
//!    → legacy Office by name; RIFF → WebP/WAVE/AVI; an ID3v2 tag → the
//!    audio format its name says (FLAC, AAC, MP3), else `audio/mpeg`.
//! 3. Text-borne formats told by their content (#124, `sniff`): SVG by its
//!    markup (an `svg` or namespace-bound `p:svg` root; a prolog running
//!    past the header only under a `.svg` name and an XML start), STL as an
//!    ASCII solid or, under a `.stl` name, a size-consistent binary mesh.
//! 4. Bytes recognising nothing (text, unknown) → by extension, but only
//!    for a type without a signature (text, JSON, source code, …):
//!    every format in [`SIGNED`] or a container family always starts with
//!    magic bytes [`by_bytes`] knows, so their absence proves the file is
//!    not one, whatever its name — a text named `fake.jpg` or an empty
//!    `x.nef` is no image; neither is a `.svg`/`.stl` rule 3 rejected. PDF
//!    and MPEG audio are not in [`SIGNED`]: their signature may sit after
//!    leading bytes (junk before `%PDF-`, padding before an MP3 frame), so a
//!    missing one proves nothing.
//! 5. Nothing → `application/octet-stream`.
//!
//! [`detect`] is the only source of a *stored* type and of what queues
//! tasks. Readers showing a file whose bytes were never read use
//! [`display_type`]: a name-only hint, never stored.

use std::path::Path;

/// How many leading bytes [`detect`] looks at: the longest rules (an SVG
/// prolog before its `<svg` — an XML declaration, a generator or licence
/// comment, a DOCTYPE —, the first facet of an ASCII STL) fit; large media
/// is never loaded just to type it.
pub(crate) const SNIFF_LEN: u64 = 4096;

const OCTET_STREAM: &str = "application/octet-stream";

/// The content type of a file named `name` (a path; only its extension
/// counts) of `size` bytes whose first bytes are `header` (at most
/// [`SNIFF_LEN`]; empty only for an empty file).
pub fn detect(name: &str, header: &[u8], size: u64) -> &'static str {
    let ext = extension(name);
    let ext = ext.as_deref();
    by_bytes(header, ext)
        .or_else(|| sniff::svg(header, ext, size))
        .or_else(|| sniff::stl(header, ext, size))
        .or_else(|| ext.filter(|e| !has_signature(e)).and_then(by_extension))
        .unwrap_or(OCTET_STREAM)
}

/// The content type a reader shows for a file (listings, the HTML/Kodi
/// index, DAV PROPFIND `getcontenttype`): the `stored` [`detect`]ion when
/// there is one, else [`name_hint`] for a file whose bytes were never read
/// (not indexed yet, re-hash pending, a pre-column row); `None` for a
/// directory. **Display only** — never stored, never used to queue tasks
/// or assign workers: those read `entry.content_type`, which only
/// [`detect`] writes.
pub(crate) fn display_type(
    stored: Option<String>,
    name: &str,
    entry_type: crate::entity::entry::EntryType,
) -> Option<String> {
    (entry_type != crate::entity::entry::EntryType::Directory)
        .then(|| stored.unwrap_or_else(|| name_hint(name).to_string()))
}

/// What `name`'s extension alone suggests (`foto.jpg` → `image/jpeg`), so
/// an unread file shows the right icon before a scan. Unlike [`detect`] it
/// trusts the name for signed formats too, which is why it stays private
/// to [`display_type`].
fn name_hint(name: &str) -> &'static str {
    extension(name)
        .as_deref()
        .and_then(by_extension)
        .unwrap_or(OCTET_STREAM)
}

/// Whether `a` and `b` have the same extension (ignoring case): the only
/// part of a name [`detect`] reads, so a rename keeping it keeps the type.
pub(crate) fn same_extension(a: &str, b: &str) -> bool {
    extension(a) == extension(b)
}

/// The lower-cased extension of `name`'s last segment.
fn extension(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

/// The type an extension names ([`EXTRA_TYPES`], else `mime_guess`).
fn by_extension(ext: &str) -> Option<&'static str> {
    EXTRA_TYPES
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, t)| *t)
        .or_else(|| mime_guess::from_ext(ext).first_raw())
}

/// Types `mime_guess` does not know or gets wrong (it calls `.cbz` RAR).
const EXTRA_TYPES: [(&str, &str); 9] = [
    ("3fr", "image/x-hasselblad-3fr"),
    ("cbz", "application/vnd.comicbook+zip"),
    ("iiq", "image/x-phaseone-iiq"),
    ("mef", "image/x-mamiya-mef"),
    ("mos", "image/x-leaf-mos"),
    ("numbers", "application/vnd.apple.numbers"),
    ("pages", "application/vnd.apple.pages"),
    ("srw", "image/x-samsung-srw"),
    ("stl", "model/stl"),
];

/// Whether files named `.ext` always carry content [`by_bytes`] or `sniff`
/// recognises: a container family member, a format with its own signature
/// or a sniffed one. Without it such a name proves nothing.
fn has_signature(ext: &str) -> bool {
    [&TIFF_RAW[..], &ZIP_BASED, &OLE_BASED, &ISO_BMFF]
        .iter()
        .any(|family| family.contains(&ext))
        || by_extension(ext).is_some_and(|t| SIGNED.contains(&t) || sniff::SNIFFED.contains(&t))
}

/// The specific types [`by_bytes`] names by a signature of their own that
/// every such file starts with.
const SIGNED: [&str; 26] = [
    "application/gzip",
    "application/vnd.rar",
    "application/wasm",
    "application/x-7z-compressed",
    "application/x-bzip2",
    "application/x-rar-compressed",
    "application/x-xz",
    "application/zip",
    "audio/flac",
    "audio/ogg",
    "audio/wav",
    "audio/x-matroska",
    "image/bmp",
    "image/gif",
    "image/jpeg",
    "image/png",
    "image/tiff",
    "image/webp",
    "image/x-canon-cr2",
    "image/x-icon",
    "image/x-olympus-orf",
    "image/x-panasonic-rw2",
    "video/ogg",
    "video/webm",
    "video/x-matroska",
    "video/x-msvideo",
];

/// Camera RAW formats stored in a TIFF container: their bytes alone read
/// as a TIFF, so the name refines it.
const TIFF_RAW: [&str; 17] = [
    "3fr", "arw", "cr2", "dcr", "dng", "erf", "iiq", "kdc", "mef", "mos", "nef", "nrw", "pef",
    "rwl", "sr2", "srf", "srw",
];

/// Formats stored in a ZIP container. Not `.key` (Keynote): the name is
/// common for PEM key files, which are text.
const ZIP_BASED: [&str; 31] = [
    "apk", "cbz", "docm", "docx", "dotm", "dotx", "epub", "jar", "kmz", "numbers", "odg", "odp",
    "ods", "odt", "otg", "otp", "ots", "ott", "pages", "potm", "potx", "ppsm", "ppsx", "pptm",
    "pptx", "xlsm", "xlsx", "xltm", "xltx", "xpi", "xps",
];

/// Formats stored in an OLE compound file (legacy Office).
const OLE_BASED: [&str; 4] = ["doc", "msg", "ppt", "xls"];

/// Audio formats an ID3v2 tag may precede: the tag is a container, not a
/// format of its own.
const ID3_TAGGED: [&str; 3] = ["aac", "flac", "mp3"];

/// Formats stored in an ISO-BMFF (QuickTime) container.
const ISO_BMFF: [&str; 14] = [
    "3g2", "3gp", "avif", "cr3", "heic", "heif", "m4a", "m4b", "m4p", "m4v", "mj2", "mov", "mp4",
    "qt",
];

/// `ext`'s type when the extension is one of `family`.
fn refine(ext: Option<&str>, family: &[&str]) -> Option<&'static str> {
    ext.filter(|e| family.contains(e)).and_then(by_extension)
}

/// The type `data`'s magic bytes name, refined by `ext` within a container
/// family; `None` when they name nothing.
fn by_bytes(data: &[u8], ext: Option<&str>) -> Option<&'static str> {
    let at = |offset: usize, sig: &[u8]| data.get(offset..offset + sig.len()) == Some(sig);
    let t = match data {
        // Before the weaker ICO header an ftyp box of 256 bytes would match.
        _ if at(4, b"ftyp") => return iso_bmff(data, ext),
        // Old QuickTime files start with another atom; a size starting
        // with NUL keeps text ("The wide …") out.
        [0, ..]
            if [b"moov", b"mdat", b"wide", b"free", b"skip", b"pnot"]
                .iter()
                .any(|a| at(4, *a)) =>
        {
            refine(ext, &ISO_BMFF).unwrap_or(OCTET_STREAM)
        }
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, ..] => "image/png",
        _ if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") => "image/gif",
        [b'B', b'M', ..] if has_dib_header(data) => "image/bmp",
        // Reserved 0, type 1, at least one image, a zero reserved byte in
        // the first directory entry.
        [0, 0, 1, 0, c0, c1, _, _, _, 0, ..] if (*c0, *c1) != (0, 0) => "image/x-icon",
        // Classic TIFF, then BigTIFF.
        _ if [b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"]
            .iter()
            .any(|m| data.starts_with(*m)) =>
        {
            tiff(data, ext)
        }
        _ if data.starts_with(b"IIRO")
            || data.starts_with(b"IIRS")
            || data.starts_with(b"MMOR") =>
        {
            "image/x-olympus-orf"
        }
        _ if data.starts_with(b"IIU\0") => "image/x-panasonic-rw2",
        _ if data.starts_with(b"RIFF") && at(8, b"WEBP") => "image/webp",
        // RIFF, its big-endian RIFX and its 64-bit RF64.
        _ if is_riff(data) && at(8, b"WAVE") => "audio/wav",
        _ if is_riff(data) && at(8, b"AVI ") => "video/x-msvideo",
        _ if data.starts_with(b"%PDF-") => "application/pdf",
        [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, ..] => {
            refine(ext, &OLE_BASED).unwrap_or("application/x-ole-storage")
        }
        _ if data.starts_with(b"PK\x03\x04")
            || data.starts_with(b"PK\x05\x06")
            || data.starts_with(b"PK\x07\x08") =>
        {
            refine(ext, &ZIP_BASED).unwrap_or("application/zip")
        }
        [0x1A, 0x45, 0xDF, 0xA3, ..] => matroska(data, ext),
        _ if data.starts_with(b"OggS") => refine(ext, &["ogv"]).unwrap_or("audio/ogg"),
        _ if data.starts_with(b"fLaC") => "audio/flac",
        _ if is_id3(data) => refine(ext, &ID3_TAGGED).unwrap_or("audio/mpeg"),
        // An MPEG audio layer II/III frame sync (MPEG-1, -2, -2.5 for III).
        [
            0xFF,
            0xFD | 0xFC | 0xF5 | 0xF4 | 0xFB | 0xFA | 0xF3 | 0xF2 | 0xE3 | 0xE2,
            ..,
        ] => "audio/mpeg",
        _ if data.starts_with(b"Rar!\x1A\x07") => "application/vnd.rar",
        [0x1F, 0x8B, ..] => "application/gzip",
        _ if is_bzip2(data) => "application/x-bzip2",
        _ if data.starts_with(b"\xFD7zXZ\0") => "application/x-xz",
        _ if data.starts_with(b"7z\xBC\xAF\x27\x1C") => "application/x-7z-compressed",
        _ if data.starts_with(b"\x7FELF") => "application/x-executable",
        _ if data.starts_with(b"\0asm") => "application/wasm",
        _ => return None,
    };
    Some(t)
}

/// A TIFF container: Canon CR2 by its bytes ("CR" at offset 8), another
/// TIFF-based RAW by its extension, else a plain TIFF.
fn tiff(data: &[u8], ext: Option<&str>) -> &'static str {
    if data.get(8..10) == Some(b"CR") {
        return "image/x-canon-cr2";
    }
    refine(ext, &TIFF_RAW).unwrap_or("image/tiff")
}

/// An ISO-BMFF file by its `ftyp` brands: the first specific brand (major
/// first, then the compatible ones) decides, else the first generic one;
/// an unknown brand leaves an ISO-BMFF extension, else an audio, video or
/// image one without a signature of its own, to decide.
fn iso_bmff(data: &[u8], ext: Option<&str>) -> Option<&'static str> {
    let box_end = data
        .get(0..4)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map_or(0, |b| u32::from_be_bytes(b) as usize)
        .min(data.len());
    let major = data.get(8..12).into_iter();
    let (compatible, _) = data
        .get(16..box_end.max(16))
        .unwrap_or(&[])
        .as_chunks::<4>();
    let brands: Vec<&[u8]> = major
        .chain(compatible.iter().map(|b| b.as_slice()))
        .collect();
    let known: Vec<(&'static str, bool)> = brands.iter().filter_map(|b| brand(b)).collect();
    if let Some((t, _)) = known
        .iter()
        .find(|(_, generic)| !generic)
        .or_else(|| known.first())
    {
        return Some(t);
    }
    Some(
        refine(ext, &ISO_BMFF)
            .or_else(|| unsigned_media(ext))
            .unwrap_or(OCTET_STREAM),
    )
}

/// An extension's audio, video or image type, unless that format carries a
/// signature of its own (a `.jpg` in an ISO-BMFF box is no JPEG): an
/// ISO-BMFF file with an unknown brand (`.jp2`, `.mpg`, …) stays media.
fn unsigned_media(ext: Option<&str>) -> Option<&'static str> {
    ext.filter(|e| !has_signature(e))
        .and_then(by_extension)
        .filter(|t| {
            ["audio/", "video/", "image/"]
                .iter()
                .any(|p| t.starts_with(p))
        })
}

/// The type an ISO-BMFF brand names and whether the brand is generic (a
/// container profile a more specific brand may refine).
fn brand(b: &[u8]) -> Option<(&'static str, bool)> {
    Some(match b {
        b"heic" | b"heix" | b"heim" | b"heis" => ("image/heic", false),
        b"hevc" | b"hevx" | b"hevm" | b"hevs" => ("image/heic-sequence", false),
        b"avif" | b"avis" => ("image/avif", false),
        b"mif1" => ("image/heif", true),
        b"msf1" => ("image/heif-sequence", true),
        b"mp41" | b"mp42" | b"avc1" | b"dash" | b"mp71" => ("video/mp4", false),
        b"isom" | b"iso2" | b"iso3" | b"iso4" | b"iso5" | b"iso6" => ("video/mp4", true),
        b"M4V " | b"M4VH" | b"M4VP" => ("video/x-m4v", false),
        b"M4A " | b"M4B " | b"M4P " => ("audio/mp4", false),
        b"qt  " => ("video/quicktime", false),
        b"crx " => ("image/x-canon-cr3", false),
        b"3g2a" | b"3g2b" | b"3g2c" => ("video/3gpp2", false),
        _ if b.starts_with(b"3gp") => ("video/3gpp", false),
        _ => return None,
    })
}

/// An EBML (Matroska) file by its DocType: WebM, else Matroska audio or
/// video by extension.
fn matroska(data: &[u8], ext: Option<&str>) -> &'static str {
    if data.windows(4).any(|w| w == b"webm") {
        "video/webm"
    } else {
        refine(ext, &["mka"]).unwrap_or("video/x-matroska")
    }
}

/// Whether a `BM` file carries a known BMP DIB header size at offset 14 —
/// `BM` alone is too weak (any text starting "BMW…").
fn has_dib_header(data: &[u8]) -> bool {
    data.get(14..18)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .is_some_and(|b| matches!(u32::from_le_bytes(b), 12 | 40 | 52 | 56 | 64 | 108 | 124))
}

/// An ID3v2 tag: "ID3", major version 2–4, revision 0, flags, then a
/// syncsafe size (every byte < 0x80) — "ID3" alone is printable text.
fn is_id3(data: &[u8]) -> bool {
    matches!(data, [b'I', b'D', b'3', 2..=4, 0, _, s0, s1, s2, s3, ..]
        if [s0, s1, s2, s3].iter().all(|b| **b < 0x80))
}

fn is_riff(data: &[u8]) -> bool {
    [b"RIFF", b"RIFX", b"RF64"]
        .iter()
        .any(|m| data.starts_with(*m))
}

/// A bzip2 stream: "BZh", a block size `1`–`9`, then the block magic (π)
/// or, for an empty stream, the end-of-stream magic (√π) — "BZh" alone is
/// printable text.
fn is_bzip2(data: &[u8]) -> bool {
    matches!(data, [b'B', b'Z', b'h', b'1'..=b'9', ..])
        && matches!(
            data.get(4..10),
            Some(b"\x31\x41\x59\x26\x53\x59" | b"\x17\x72\x45\x38\x50\x90")
        )
}

mod sniff;
#[cfg(test)]
mod tests;
