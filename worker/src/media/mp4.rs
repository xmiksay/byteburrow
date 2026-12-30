//! MP4/QuickTime (ISO BMFF) probe: the top-level boxes are walked by their
//! headers (the media data is seeked over), only `moov` is read — `mvhd`
//! for the duration and creation time, the first video track's `tkhd` for
//! the resolution.

use std::io::{Read, Seek, SeekFrom};

use crate::api::VideoInfo;

/// Largest `moov` box read; a larger one is given up on.
const MAX_MOOV: u64 = 32 * 1024 * 1024;
/// Most top-level boxes walked.
const MAX_BOXES: usize = 64;
/// Seconds from 1904-01-01 (the MP4 epoch) to 1970-01-01.
const MP4_EPOCH_OFFSET: i64 = 2_082_844_800;

pub(super) fn probe<R: Read + Seek>(r: &mut R) -> Option<VideoInfo> {
    let mut container = "mp4";
    let mut pos = 0u64;
    for _ in 0..MAX_BOXES {
        r.seek(SeekFrom::Start(pos)).ok()?;
        let mut head = [0u8; 8];
        r.read_exact(&mut head).ok()?;
        let kind: [u8; 4] = head[4..8].try_into().ok()?;
        let (size, header) = match u32::from_be_bytes(head[0..4].try_into().ok()?) {
            1 => {
                let mut large = [0u8; 8];
                r.read_exact(&mut large).ok()?;
                (u64::from_be_bytes(large), 16)
            }
            // Runs to the end of the file: the last box.
            0 => (u64::MAX, 8),
            n => (u64::from(n), 8),
        };
        if size < header {
            return None;
        }
        match &kind {
            b"ftyp" => {
                let mut brand = [0u8; 4];
                r.read_exact(&mut brand).ok()?;
                if &brand == b"qt  " {
                    container = "quicktime";
                }
            }
            b"moov" => {
                let len = size - header;
                if len > MAX_MOOV {
                    return None;
                }
                let mut moov = vec![0u8; usize::try_from(len).ok()?];
                r.read_exact(&mut moov).ok()?;
                return Some(parse_moov(&moov, container));
            }
            _ => {}
        }
        pos = pos.checked_add(size)?;
    }
    None
}

/// The child boxes of `data`: `(type, payload)`.
fn boxes(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let size = usize::try_from(u32::from_be_bytes(rest.get(0..4)?.try_into().ok()?)).ok()?;
        let kind = rest.get(4..8)?;
        let size = if size == 0 { rest.len() } else { size };
        let payload = rest.get(8..size)?;
        let item = (kind, payload);
        rest = &rest[size..];
        Some(item)
    })
}

fn parse_moov(moov: &[u8], container: &str) -> VideoInfo {
    let mut info = VideoInfo {
        container: container.to_string(),
        ..Default::default()
    };
    for (kind, payload) in boxes(moov) {
        match kind {
            b"mvhd" => {
                if let Some((created, timescale, duration)) = mvhd(payload) {
                    info.recorded_at = (created > MP4_EPOCH_OFFSET as u64)
                        .then(|| i64::try_from(created).ok().map(|c| c - MP4_EPOCH_OFFSET))
                        .flatten();
                    info.duration_ms = duration_ms(duration, timescale);
                }
            }
            b"trak" if info.width.is_none() => {
                if let Some((w, h)) = video_track_size(payload) {
                    info.width = Some(w);
                    info.height = Some(h);
                }
            }
            _ => {}
        }
    }
    info
}

fn be32(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_be_bytes(
        d.get(at..at + 4)?.try_into().ok()?,
    )))
}

fn be64(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(d.get(at..at + 8)?.try_into().ok()?))
}

/// `(creation time, timescale, duration)` of an `mvhd` payload.
fn mvhd(d: &[u8]) -> Option<(u64, u64, u64)> {
    match d.first()? {
        0 => Some((be32(d, 4)?, be32(d, 12)?, be32(d, 16)?)),
        1 => Some((be64(d, 4)?, be32(d, 20)?, be64(d, 24)?)),
        _ => None,
    }
}

/// `duration / timescale` in milliseconds; `None` for an unknown (all
/// ones) or zero duration.
fn duration_ms(duration: u64, timescale: u64) -> Option<u64> {
    if timescale == 0 || duration == 0 || duration == u64::from(u32::MAX) || duration == u64::MAX {
        return None;
    }
    u64::try_from(u128::from(duration) * 1000 / u128::from(timescale)).ok()
}

/// The `tkhd` size of a track whose handler is `vide`.
fn video_track_size(trak: &[u8]) -> Option<(u32, u32)> {
    let video = boxes(trak)
        .filter(|(k, _)| *k == b"mdia")
        .flat_map(|(_, mdia)| boxes(mdia))
        .any(|(k, hdlr)| k == b"hdlr" && hdlr.get(8..12) == Some(b"vide"));
    if !video {
        return None;
    }
    let (_, tkhd) = boxes(trak).find(|(k, _)| *k == b"tkhd")?;
    // Width and height are the last two 16.16 fixed-point fields.
    let at = match tkhd.first()? {
        0 => 76,
        1 => 88,
        _ => return None,
    };
    let w = u32::try_from(be32(tkhd, at)? >> 16).ok()?;
    let h = u32::try_from(be32(tkhd, at + 4)? >> 16).ok()?;
    (w > 0 && h > 0).then_some((w, h))
}
