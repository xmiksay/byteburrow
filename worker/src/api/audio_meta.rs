//! The `audio_meta` op's contract (#99): an audio file's tags and
//! properties, or a video file's container probe. Core validates a result
//! with [`AudioMetaResult::validate`] before storing it in the `audio` and
//! `video` tables.

use serde::{Deserialize, Serialize};

/// Audio tags / video container probe (a worker kind with a core fallback,
/// like `metadata`).
pub const KIND_AUDIO_META: &str = "audio_meta";

/// Longest text value kept, in characters (cut by [`clean_text`]).
pub const MAX_TEXT_CHARS: usize = 256;
/// Largest track or disc number kept.
pub const MAX_NUMBER: u32 = 9999;
/// Longest duration kept: 100 days.
pub const MAX_DURATION_MS: u64 = 100 * 24 * 3600 * 1000;
/// Largest video side kept, in pixels.
pub const MAX_SIDE: u32 = 65_535;
/// The `recorded_at` range kept: 1900-01-01 to 2200-01-01 (Unix seconds).
pub const RECORDED_RANGE: std::ops::RangeInclusive<i64> = -2_208_988_800..=7_258_118_400;
/// The containers a video probe names.
pub const CONTAINERS: [&str; 4] = ["mp4", "quicktime", "matroska", "webm"];

/// Playlist types (`.m3u`, `.m3u8`, `.pls`, `.wax`, `.m4u`/`.mxu`, typed by
/// extension): text naming other files, no media of their own — no
/// `audio_meta`, no cover art, no DLNA track or movie.
pub const PLAYLIST_TYPES: [&str; 6] = [
    "audio/mpegurl",
    "audio/x-mpegurl",
    "audio/scpls",
    "audio/x-scpls",
    "audio/x-ms-wax",
    "video/vnd.mpegurl",
];

/// Whether `content_type` is a playlist ([`PLAYLIST_TYPES`]).
pub fn is_playlist(content_type: &str) -> bool {
    PLAYLIST_TYPES.contains(&content_type)
}

/// Whether content of `content_type` gets an `audio_meta` task.
pub fn is_media(content_type: &str) -> bool {
    (content_type.starts_with("audio/") || content_type.starts_with("video/"))
        && !is_playlist(content_type)
}

/// Whether content of `content_type` gets a `thumbnails` task for its
/// embedded cover art (audio only; the worker renders the picture like an
/// image, no cover = no thumbnails).
pub fn has_cover_art(content_type: &str) -> bool {
    content_type.starts_with("audio/") && !is_playlist(content_type)
}

/// An `audio_meta` result: `audio` for audio content, `video` for video
/// content, neither when the format is not understood (the task is done
/// all the same).
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioMetaResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioTags>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoInfo>,
}

/// The tags and properties of an audio file.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track: Option<u32>,
    pub disc: Option<u32>,
    pub genre: Option<String>,
    pub year: Option<i32>,
    pub duration_ms: Option<u64>,
    /// The file embeds a picture (its cover art).
    #[serde(default)]
    pub has_cover: bool,
}

/// What a light container probe found out about a video file.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoInfo {
    /// One of [`CONTAINERS`].
    pub container: String,
    pub duration_ms: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The container's creation time (Unix seconds), when it records one.
    pub recorded_at: Option<i64>,
}

/// `raw` as a stored text value: control characters dropped, whitespace
/// trimmed, at most [`MAX_TEXT_CHARS`] characters; `None` when nothing is
/// left.
pub fn clean_text(raw: &str) -> Option<String> {
    let kept: String = raw.chars().filter(|c| !c.is_control()).collect();
    let cut: String = kept.trim().chars().take(MAX_TEXT_CHARS).collect();
    let cut = cut.trim_end();
    (!cut.is_empty()).then(|| cut.to_string())
}

impl AudioMetaResult {
    /// Check a result received from a worker before core stores it: text
    /// as [`clean_text`] leaves it, numbers and dates in range, a known
    /// container.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(a) = &self.audio {
            for (name, value) in [
                ("title", &a.title),
                ("artist", &a.artist),
                ("album", &a.album),
                ("album_artist", &a.album_artist),
                ("genre", &a.genre),
            ] {
                if let Some(v) = value
                    && clean_text(v).as_deref() != Some(v.as_str())
                {
                    return Err(format!("{name} is not clean text"));
                }
            }
            for (name, value) in [("track", a.track), ("disc", a.disc)] {
                if value.is_some_and(|n| n == 0 || n > MAX_NUMBER) {
                    return Err(format!("{name} out of range"));
                }
            }
            if a.year.is_some_and(|y| !(1..=9999).contains(&y)) {
                return Err("year out of range".into());
            }
            check_duration(a.duration_ms)?;
        }
        if let Some(v) = &self.video {
            if !CONTAINERS.contains(&v.container.as_str()) {
                return Err(format!("unknown container {:?}", v.container));
            }
            check_duration(v.duration_ms)?;
            for side in [v.width, v.height] {
                if side.is_some_and(|s| s == 0 || s > MAX_SIDE) {
                    return Err("video size out of range".into());
                }
            }
            if v.recorded_at.is_some_and(|t| !RECORDED_RANGE.contains(&t)) {
                return Err("recorded_at out of range".into());
            }
        }
        Ok(())
    }
}

fn check_duration(ms: Option<u64>) -> Result<(), String> {
    if ms.is_some_and(|ms| ms > MAX_DURATION_MS) {
        return Err("duration out of range".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cleaned_and_cut() {
        assert_eq!(
            clean_text("  Abbey\u{0} Road \n"),
            Some("Abbey Road".into())
        );
        assert_eq!(clean_text(" \t\u{1} "), None);
        let long = "é".repeat(MAX_TEXT_CHARS + 5);
        assert_eq!(
            clean_text(&long).map(|s| s.chars().count()),
            Some(MAX_TEXT_CHARS)
        );
    }

    #[test]
    fn validation_refuses_what_extraction_never_produces() {
        let ok = AudioMetaResult {
            audio: Some(AudioTags {
                title: Some("Song".into()),
                track: Some(3),
                year: Some(1969),
                duration_ms: Some(180_000),
                ..Default::default()
            }),
            video: Some(VideoInfo {
                container: "mp4".into(),
                width: Some(1920),
                height: Some(1080),
                recorded_at: Some(1_600_000_000),
                ..Default::default()
            }),
        };
        assert_eq!(ok.validate(), Ok(()));
        assert_eq!(AudioMetaResult::default().validate(), Ok(()));
        let bad_audio = |f: fn(&mut AudioTags)| {
            let mut r = ok.clone();
            f(r.audio.as_mut().unwrap());
            r.validate()
        };
        assert!(bad_audio(|a| a.title = Some(" padded ".into())).is_err());
        assert!(bad_audio(|a| a.artist = Some("a\nb".into())).is_err());
        assert!(bad_audio(|a| a.track = Some(0)).is_err());
        assert!(bad_audio(|a| a.disc = Some(MAX_NUMBER + 1)).is_err());
        assert!(bad_audio(|a| a.year = Some(10_000)).is_err());
        assert!(bad_audio(|a| a.duration_ms = Some(MAX_DURATION_MS + 1)).is_err());
        let bad_video = |f: fn(&mut VideoInfo)| {
            let mut r = ok.clone();
            f(r.video.as_mut().unwrap());
            r.validate()
        };
        assert!(bad_video(|v| v.container = "avi".into()).is_err());
        assert!(bad_video(|v| v.width = Some(0)).is_err());
        assert!(bad_video(|v| v.recorded_at = Some(i64::MAX)).is_err());
    }

    #[test]
    fn media_types() {
        assert!(is_media("audio/mpeg") && is_media("video/mp4"));
        assert!(!is_media("image/jpeg") && !is_media("application/ogg"));
        assert!(has_cover_art("audio/flac") && !has_cover_art("video/mp4"));
        for playlist in PLAYLIST_TYPES {
            assert!(
                !is_media(playlist) && !has_cover_art(playlist),
                "{playlist}"
            );
        }
    }
}
