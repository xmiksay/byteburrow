//! Tiny media files built in code for the `audio_meta` tests (the worker's
//! and core's, feature `test-fixtures`): an ID3v2.4-tagged MP3, a FLAC with
//! Vorbis comments, an MP4 with its `moov` after the media data and a WebM
//! — each with known tags, duration and size.

/// A valid 1×1 PNG, the cover art of the audio fixtures.
pub const COVER_PNG: [u8; 67] = [
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn syncsafe(n: usize) -> [u8; 4] {
    let n = u32::try_from(n).expect("small fixture");
    [
        ((n >> 21) & 0x7F) as u8,
        ((n >> 14) & 0x7F) as u8,
        ((n >> 7) & 0x7F) as u8,
        (n & 0x7F) as u8,
    ]
}

fn id3_frame(id: &str, payload: &[u8]) -> Vec<u8> {
    let mut f = id.as_bytes().to_vec();
    f.extend_from_slice(&syncsafe(payload.len()));
    f.extend_from_slice(&[0, 0]);
    f.extend_from_slice(payload);
    f
}

/// An MP3 (MPEG-1 Layer III, 128 kbit/s CBR, 44.1 kHz) of `frames` silent
/// frames (26.1 ms each) behind an ID3v2.4 tag of UTF-8 text frames
/// `(id, text)` — e.g. `("TIT2", "Song")` — and, with `cover`, an `APIC`
/// front cover (PNG).
pub fn mp3(text: &[(&str, &str)], cover: Option<&[u8]>, frames: usize) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, value) in text {
        let mut payload = vec![3u8]; // UTF-8
        payload.extend_from_slice(value.as_bytes());
        body.extend(id3_frame(id, &payload));
    }
    if let Some(png) = cover {
        let mut payload = vec![3u8];
        payload.extend_from_slice(b"image/png\0");
        payload.push(3); // front cover
        payload.push(0); // empty description
        payload.extend_from_slice(png);
        body.extend(id3_frame("APIC", &payload));
    }
    let mut out = b"ID3\x04\x00\x00".to_vec();
    out.extend_from_slice(&syncsafe(body.len()));
    out.extend(body);
    for _ in 0..frames {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
        out.extend(frame);
    }
    out
}

fn flac_block(kind: u8, last: bool, data: &[u8]) -> Vec<u8> {
    let len = u32::try_from(data.len()).expect("small fixture");
    let mut b = vec![kind | if last { 0x80 } else { 0 }];
    b.extend_from_slice(&len.to_be_bytes()[1..]);
    b.extend_from_slice(data);
    b
}

/// A FLAC of `samples` samples at `rate` Hz (no audio frames: the duration
/// comes from STREAMINFO) with Vorbis `comments` (`"KEY=value"`) and, with
/// `cover`, a front-cover PICTURE block.
pub fn flac(comments: &[&str], rate: u32, samples: u64, cover: Option<&[u8]>) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(&4096u16.to_be_bytes());
    info.extend_from_slice(&4096u16.to_be_bytes());
    info.extend_from_slice(&[0; 6]); // frame sizes unknown
    // 20 bits rate, 3 bits channels - 1 (stereo), 5 bits bps - 1 (16), 36
    // bits samples.
    let packed = (u64::from(rate) << 44) | (1 << 41) | (15 << 36) | (samples & 0xF_FFFF_FFFF);
    info.extend_from_slice(&packed.to_be_bytes());
    info.extend_from_slice(&[0; 16]); // MD5 unknown
    let mut vorbis = Vec::new();
    let vendor = b"byteburrow";
    vorbis.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vorbis.extend_from_slice(vendor);
    vorbis.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        vorbis.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vorbis.extend_from_slice(c.as_bytes());
    }
    let mut out = b"fLaC".to_vec();
    out.extend(flac_block(0, false, &info));
    out.extend(flac_block(4, cover.is_none(), &vorbis));
    if let Some(png) = cover {
        let mut pic = Vec::new();
        pic.extend_from_slice(&3u32.to_be_bytes());
        pic.extend_from_slice(&9u32.to_be_bytes());
        pic.extend_from_slice(b"image/png");
        pic.extend_from_slice(&0u32.to_be_bytes());
        for v in [1u32, 1, 32, 0] {
            pic.extend_from_slice(&v.to_be_bytes());
        }
        pic.extend_from_slice(&(png.len() as u32).to_be_bytes());
        pic.extend_from_slice(png);
        out.extend(flac_block(6, true, &pic));
    }
    out
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut b = u32::try_from(payload.len() + 8)
        .expect("small fixture")
        .to_be_bytes()
        .to_vec();
    b.extend_from_slice(kind);
    b.extend_from_slice(payload);
    b
}

fn trak(handler: &[u8; 4], width: u32, height: u32) -> Vec<u8> {
    let mut tkhd = vec![0u8; 84];
    tkhd[76..80].copy_from_slice(&(width << 16).to_be_bytes());
    tkhd[80..84].copy_from_slice(&(height << 16).to_be_bytes());
    let mut hdlr = vec![0u8; 24];
    hdlr[8..12].copy_from_slice(handler);
    let mdia = mp4_box(b"mdia", &mp4_box(b"hdlr", &hdlr));
    mp4_box(b"trak", &[mp4_box(b"tkhd", &tkhd), mdia].concat())
}

/// An MP4 (`brand`, e.g. `isom` or `qt  `) of `media` bytes of media data
/// followed by its `moov`: `duration` units of `timescale`, created at
/// `created` (seconds since 1904), a sound track and a `width`×`height`
/// video track.
pub fn mp4(
    brand: &[u8; 4],
    timescale: u32,
    duration: u32,
    created: u32,
    size: (u32, u32),
    media: usize,
) -> Vec<u8> {
    let mut mvhd = vec![0u8; 100];
    mvhd[4..8].copy_from_slice(&created.to_be_bytes());
    mvhd[12..16].copy_from_slice(&timescale.to_be_bytes());
    mvhd[16..20].copy_from_slice(&duration.to_be_bytes());
    let moov = [
        mp4_box(b"mvhd", &mvhd),
        trak(b"soun", 0, 0),
        trak(b"vide", size.0, size.1),
    ]
    .concat();
    let mut ftyp = brand.to_vec();
    ftyp.extend_from_slice(&[0, 0, 2, 0]);
    ftyp.extend_from_slice(brand);
    [
        mp4_box(b"ftyp", &ftyp),
        mp4_box(b"mdat", &vec![0u8; media]),
        mp4_box(b"moov", &moov),
    ]
    .concat()
}

/// An EBML element with an 8-byte size.
fn ebml(id: u32, payload: &[u8]) -> Vec<u8> {
    let id_bytes = id.to_be_bytes();
    let skip = id_bytes.iter().take_while(|b| **b == 0).count();
    let mut e = id_bytes[skip..].to_vec();
    e.push(0x01);
    e.extend_from_slice(&(payload.len() as u64).to_be_bytes()[1..]);
    e.extend_from_slice(payload);
    e
}

/// A Matroska/WebM file (`doc_type`): a segment of unknown size holding a
/// SeekHead, `Info` (1 ms ticks, `duration_ms`, `date_ns` after 2001), an
/// audio and a `width`×`height` video track, then a cluster.
pub fn mkv(doc_type: &str, duration_ms: f64, date_ns: i64, size: (u32, u32)) -> Vec<u8> {
    let info = [
        ebml(0x2A_D7B1, &1_000_000u32.to_be_bytes()),
        ebml(0x4489, &duration_ms.to_be_bytes()),
        ebml(0x4461, &date_ns.to_be_bytes()),
    ]
    .concat();
    let video = [
        ebml(0xB0, &size.0.to_be_bytes()),
        ebml(0xBA, &size.1.to_be_bytes()),
    ]
    .concat();
    let tracks = [
        ebml(0xAE, &ebml(0x83, &[2])),
        ebml(0xAE, &[ebml(0x83, &[1]), ebml(0xE0, &video)].concat()),
    ]
    .concat();
    let mut out = ebml(0x1A45_DFA3, &ebml(0x4282, doc_type.as_bytes()));
    out.extend_from_slice(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    out.extend(ebml(0x114D_9B74, &[0u8; 40]));
    out.extend(ebml(0x1549_A966, &info));
    out.extend(ebml(0x1654_AE6B, &tracks));
    out.extend(ebml(0x1F43_B675, &[0u8; 64]));
    out
}
