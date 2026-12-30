//! Matroska/WebM probe: the EBML header names the container, then the
//! segment's children are walked by their headers up to the first cluster
//! — `Info` for the duration and creation date, `Tracks` for the first
//! video track's pixel size.

use std::io::{Read, Seek, SeekFrom};

use crate::api::VideoInfo;

const EBML: u64 = 0x1A45_DFA3;
const DOC_TYPE: u64 = 0x4282;
const SEGMENT: u64 = 0x1853_8067;
const INFO: u64 = 0x1549_A966;
const TIMESTAMP_SCALE: u64 = 0x2A_D7B1;
const DURATION: u64 = 0x4489;
const DATE_UTC: u64 = 0x4461;
const TRACKS: u64 = 0x1654_AE6B;
const TRACK_ENTRY: u64 = 0xAE;
const TRACK_TYPE: u64 = 0x83;
const VIDEO: u64 = 0xE0;
const PIXEL_WIDTH: u64 = 0xB0;
const PIXEL_HEIGHT: u64 = 0xBA;
const CLUSTER: u64 = 0x1F43_B675;

/// Largest `Info`/`Tracks` element (and EBML header) read.
const MAX_ELEMENT: u64 = 4 * 1024 * 1024;
/// Most segment children walked.
const MAX_ELEMENTS: usize = 64;
/// Seconds from 1970-01-01 to 2001-01-01 (the Matroska date epoch).
const MKV_EPOCH_OFFSET: i64 = 978_307_200;

/// An element size whose every value bit is set: unknown (live streams).
const UNKNOWN: u64 = u64::MAX;

pub(super) fn probe<R: Read + Seek>(r: &mut R) -> Option<VideoInfo> {
    let (id, size) = header(r)?;
    if id != EBML || size > MAX_ELEMENT {
        return None;
    }
    let ebml = read_payload(r, size)?;
    let container = match children(&ebml).find(|(id, _)| *id == DOC_TYPE)?.1 {
        b"webm" => "webm",
        b"matroska" => "matroska",
        _ => return None,
    };
    let mut info = VideoInfo {
        container: container.to_string(),
        ..Default::default()
    };
    let (id, _) = header(r)?;
    if id != SEGMENT {
        return Some(info);
    }
    for _ in 0..MAX_ELEMENTS {
        let Some((id, size)) = header(r) else { break };
        match id {
            CLUSTER => break,
            INFO | TRACKS if size <= MAX_ELEMENT => {
                let payload = read_payload(r, size)?;
                if id == INFO {
                    parse_info(&payload, &mut info);
                } else {
                    parse_tracks(&payload, &mut info);
                }
            }
            _ if size == UNKNOWN => break,
            _ => {
                r.seek(SeekFrom::Current(i64::try_from(size).ok()?)).ok()?;
            }
        }
    }
    Some(info)
}

/// An EBML variable-length integer: `(value, length)`; `keep_marker` keeps
/// the length marker bit (element ids do). All value bits set = unknown.
fn vint(bytes: &[u8], keep_marker: bool) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return None;
    }
    // `len` is 1..=8; at 8 the first byte holds no value bits.
    let mask = 0xFFu8.checked_shr(len as u32).unwrap_or(0);
    let mut value = u64::from(if keep_marker { first } else { first & mask });
    for b in bytes.get(1..len)? {
        value = (value << 8) | u64::from(*b);
    }
    let all_ones = (1u64 << (7 * len)) - 1;
    if !keep_marker && value == all_ones {
        value = UNKNOWN;
    }
    Some((value, len))
}

/// The next element header in the stream: `(id, payload size)`.
fn header<R: Read>(r: &mut R) -> Option<(u64, u64)> {
    let id = read_vint(r, true)?;
    let size = read_vint(r, false)?;
    Some((id, size))
}

fn read_vint<R: Read>(r: &mut R, keep_marker: bool) -> Option<u64> {
    let mut buf = [0u8; 8];
    r.read_exact(&mut buf[..1]).ok()?;
    let len = buf[0].leading_zeros() as usize + 1;
    if len > 8 || (keep_marker && len > 4) {
        return None;
    }
    r.read_exact(&mut buf[1..len]).ok()?;
    vint(&buf[..len], keep_marker).map(|(v, _)| v)
}

fn read_payload<R: Read>(r: &mut R, size: u64) -> Option<Vec<u8>> {
    let mut data = vec![0u8; usize::try_from(size).ok()?];
    r.read_exact(&mut data).ok()?;
    Some(data)
}

/// The child elements of `data`: `(id, payload)`.
fn children(data: &[u8]) -> impl Iterator<Item = (u64, &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let (id, id_len) = vint(rest, true)?;
        let (size, size_len) = vint(rest.get(id_len..)?, false)?;
        let start = id_len + size_len;
        let end = start.checked_add(usize::try_from(size).ok()?)?;
        let payload = rest.get(start..end)?;
        rest = &rest[end..];
        Some((id, payload))
    })
}

fn uint(d: &[u8]) -> Option<u64> {
    (d.len() <= 8).then(|| d.iter().fold(0u64, |v, b| (v << 8) | u64::from(*b)))
}

fn float(d: &[u8]) -> Option<f64> {
    match d.len() {
        4 => Some(f64::from(f32::from_be_bytes(d.try_into().ok()?))),
        8 => Some(f64::from_be_bytes(d.try_into().ok()?)),
        _ => None,
    }
}

fn parse_info(payload: &[u8], info: &mut VideoInfo) {
    let mut scale = 1_000_000u64; // nanoseconds per tick, the default
    let mut duration = None;
    for (id, value) in children(payload) {
        match id {
            TIMESTAMP_SCALE => scale = uint(value).filter(|s| *s > 0).unwrap_or(scale),
            DURATION => duration = float(value),
            DATE_UTC if value.len() == 8 => {
                let ns = i64::from_be_bytes(value.try_into().unwrap_or_default());
                info.recorded_at = Some(MKV_EPOCH_OFFSET + ns / 1_000_000_000);
            }
            _ => {}
        }
    }
    info.duration_ms = duration
        .map(|ticks| ticks * scale as f64 / 1e6)
        .filter(|ms| ms.is_finite() && *ms >= 1.0 && *ms < u64::MAX as f64)
        .map(|ms| ms as u64);
}

fn parse_tracks(payload: &[u8], info: &mut VideoInfo) {
    for (_, entry) in children(payload).filter(|(id, _)| *id == TRACK_ENTRY) {
        let is_video = children(entry).any(|(id, v)| id == TRACK_TYPE && uint(v) == Some(1));
        let Some((_, video)) = children(entry).find(|(id, _)| *id == VIDEO) else {
            continue;
        };
        let side = |want| {
            children(video)
                .find(|(id, _)| *id == want)
                .and_then(|(_, v)| uint(v))
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0)
        };
        if is_video && let (Some(w), Some(h)) = (side(PIXEL_WIDTH), side(PIXEL_HEIGHT)) {
            info.width = Some(w);
            info.height = Some(h);
            return;
        }
    }
}
