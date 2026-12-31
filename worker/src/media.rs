//! The `audio_meta` extraction shared by core's fallback path and the
//! worker's op (#99, like [`crate::exif`]): audio tags and properties with
//! `lofty`, and a light container probe of MP4/QuickTime and
//! Matroska/WebM video for duration, resolution and creation time. Both
//! read through `Read + Seek` — a local file, or [`RangeReader`] over
//! ranged requests — and never read a whole video.
//!
//! Best effort: a format it does not understand, or a file it cannot
//! parse, yields no data (an empty [`AudioMetaResult`]), never an error.

use std::io::{Read, Seek};

use crate::api::{AudioMetaResult, MAX_DURATION_MS, MAX_SIDE, RECORDED_RANGE, VideoInfo};

mod audio;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod fixtures;
mod mkv;
mod mp4;
mod reader;

pub use audio::cover;
pub use reader::{BUDGET, RangeReader};

/// The tags of audio content, the probe of video content (by the detected
/// `content_type`); empty for anything else and on any parse failure.
pub fn probe<R: Read + Seek>(reader: R, content_type: &str) -> AudioMetaResult {
    if content_type.starts_with("audio/") {
        let mut audio = audio::tags(reader);
        if let Some(a) = audio.as_mut() {
            a.duration_ms = a.duration_ms.filter(|ms| *ms <= MAX_DURATION_MS);
        }
        return AudioMetaResult { audio, video: None };
    }
    if content_type.starts_with("video/") {
        return AudioMetaResult {
            audio: None,
            video: video(reader).map(in_range),
        };
    }
    AudioMetaResult::default()
}

/// The container probe: MP4/QuickTime by its first box, Matroska/WebM by
/// its EBML magic.
fn video<R: Read + Seek>(mut reader: R) -> Option<VideoInfo> {
    let mut head = [0u8; 12];
    reader.read_exact(&mut head).ok()?;
    reader.rewind().ok()?;
    match head {
        [0x1A, 0x45, 0xDF, 0xA3, ..] => mkv::probe(&mut reader),
        [_, _, _, _, b'f', b't', b'y', b'p', ..]
        | [_, _, _, _, b'm', b'o', b'o', b'v', ..]
        | [_, _, _, _, b'w', b'i', b'd', b'e', ..]
        | [_, _, _, _, b'm', b'd', b'a', b't', ..] => mp4::probe(&mut reader),
        _ => None,
    }
}

/// `v` with every value the contract refuses (`AudioMetaResult::validate`)
/// dropped.
fn in_range(mut v: VideoInfo) -> VideoInfo {
    v.duration_ms = v.duration_ms.filter(|ms| *ms <= MAX_DURATION_MS);
    if v.width.is_none_or(|w| w > MAX_SIDE) || v.height.is_none_or(|h| h > MAX_SIDE) {
        (v.width, v.height) = (None, None);
    }
    v.recorded_at = v.recorded_at.filter(|t| RECORDED_RANGE.contains(t));
    v
}

/// Exactly `len` bytes of `r`, or `None` when it ends first. The buffer
/// grows as bytes arrive instead of being allocated at the size a (possibly
/// crafted) header declares, so a truncated file costs only its own bytes.
fn read_exact_grow<R: Read>(r: &mut R, len: u64) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    r.take(len).read_to_end(&mut data).ok()?;
    (data.len() as u64 == len).then_some(data)
}

#[cfg(test)]
mod tests;
