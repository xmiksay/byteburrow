use std::io::Cursor;

use super::fixtures::{COVER_PNG, flac, mkv, mp3, mp4};
use super::*;
use crate::api::{AudioTags, VideoInfo};

fn audio(data: Vec<u8>, content_type: &str) -> AudioTags {
    probe(Cursor::new(data), content_type)
        .audio
        .expect("audio tags")
}

fn video_of(data: Vec<u8>) -> VideoInfo {
    probe(Cursor::new(data), "video/mp4")
        .video
        .expect("video info")
}

#[test]
fn an_id3_tagged_mp3_yields_every_tag_and_its_cover() {
    let data = mp3(
        &[
            ("TIT2", "Come Together"),
            ("TPE1", "The Beatles"),
            ("TALB", "Abbey Road"),
            ("TPE2", "Beatles, The"),
            ("TRCK", "1/17"),
            ("TPOS", "1/1"),
            ("TCON", "Rock"),
            ("TDRC", "1969-09-26"),
        ],
        Some(&COVER_PNG),
        200,
    );
    let tags = audio(data.clone(), "audio/mpeg");
    assert_eq!(tags.title.as_deref(), Some("Come Together"));
    assert_eq!(tags.artist.as_deref(), Some("The Beatles"));
    assert_eq!(tags.album.as_deref(), Some("Abbey Road"));
    assert_eq!(tags.album_artist.as_deref(), Some("Beatles, The"));
    assert_eq!((tags.track, tags.disc), (Some(1), Some(1)));
    assert_eq!(tags.genre.as_deref(), Some("Rock"));
    assert_eq!(tags.year, Some(1969));
    assert!(tags.has_cover);
    // 200 frames of 1152 samples at 44.1 kHz.
    let ms = tags.duration_ms.expect("duration");
    assert!((5000..=5400).contains(&ms), "{ms} ms");
    assert_eq!(cover(Cursor::new(data)).as_deref(), Some(&COVER_PNG[..]));
}

#[test]
fn a_flac_yields_vorbis_comments_and_the_streaminfo_duration() {
    let data = flac(
        &[
            "TITLE=Song",
            "ARTIST=Band",
            "ALBUM=Record",
            "TRACKNUMBER=7",
            "DISCNUMBER=2",
            "GENRE=Jazz",
            "DATE=2001",
        ],
        48_000,
        48_000 * 90,
        None,
    );
    let tags = audio(data.clone(), "audio/flac");
    assert_eq!(tags.title.as_deref(), Some("Song"));
    assert_eq!(tags.artist.as_deref(), Some("Band"));
    assert_eq!(tags.album.as_deref(), Some("Record"));
    assert_eq!((tags.track, tags.disc), (Some(7), Some(2)));
    assert_eq!(tags.genre.as_deref(), Some("Jazz"));
    assert_eq!(tags.year, Some(2001));
    assert_eq!(tags.duration_ms, Some(90_000));
    assert!(!tags.has_cover);
    assert_eq!(cover(Cursor::new(data)), None);
    let with_cover = flac(&["TITLE=x"], 44_100, 44_100, Some(&COVER_PNG));
    assert!(audio(with_cover.clone(), "audio/flac").has_cover);
    assert_eq!(
        cover(Cursor::new(with_cover)).as_deref(),
        Some(&COVER_PNG[..])
    );
}

#[test]
fn an_mp4_is_probed_past_its_media_data() {
    // Created 2020-09-13 12:26:40 UTC (1_600_000_000 + the 1904 offset).
    let created = (1_600_000_000i64 + 2_082_844_800) as u32;
    let info = video_of(mp4(b"isom", 600, 600 * 75, created, (1920, 1080), 4096));
    assert_eq!(
        info,
        VideoInfo {
            container: "mp4".into(),
            duration_ms: Some(75_000),
            width: Some(1920),
            height: Some(1080),
            recorded_at: Some(1_600_000_000),
        }
    );
    let qt = video_of(mp4(b"qt  ", 1000, 1500, 0, (640, 480), 10));
    assert_eq!(qt.container, "quicktime");
    assert_eq!((qt.duration_ms, qt.recorded_at), (Some(1500), None));
}

#[test]
fn a_webm_and_a_matroska_are_probed_up_to_the_first_cluster() {
    // 2021-01-01T00:00:00Z is 631_152_000 s after the Matroska epoch.
    let info = video_of(mkv(
        "webm",
        12_345.0,
        631_152_000 * 1_000_000_000,
        (1280, 720),
    ));
    assert_eq!(
        info,
        VideoInfo {
            container: "webm".into(),
            duration_ms: Some(12_345),
            width: Some(1280),
            height: Some(720),
            recorded_at: Some(1_609_459_200),
        }
    );
    assert_eq!(
        video_of(mkv("matroska", 1.0, 0, (2, 2))).container,
        "matroska"
    );
    let other = mkv("notmkv", 1.0, 0, (2, 2));
    assert_eq!(probe(Cursor::new(other), "video/x-matroska").video, None);
}

#[test]
fn unknown_or_broken_content_yields_no_data() {
    assert_eq!(
        probe(
            Cursor::new(b"RIFF\0\0\0\0AVI LIST".to_vec()),
            "video/x-msvideo"
        ),
        AudioMetaResult::default()
    );
    assert_eq!(
        probe(Cursor::new(vec![0u8; 3]), "audio/mpeg"),
        AudioMetaResult::default()
    );
    let mut truncated = mp4(b"isom", 600, 600, 0, (2, 2), 10);
    truncated.truncate(truncated.len() - 20);
    assert_eq!(probe(Cursor::new(truncated), "video/mp4").video, None);
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0];
    assert_eq!(
        probe(Cursor::new(jpeg), "image/jpeg"),
        AudioMetaResult::default()
    );
}

#[test]
fn a_ranged_reader_probes_a_large_mp4_fetching_only_its_ends() {
    let data = mp4(b"isom", 1000, 2000, 0, (320, 240), 8 * 1024 * 1024);
    let mut fetched = 0u64;
    let info = {
        let reader = RangeReader::new(data.len() as u64, |r: std::ops::Range<u64>| {
            fetched += r.end - r.start;
            Ok(data[r.start as usize..r.end as usize].to_vec())
        });
        probe(reader, "video/mp4").video.expect("video info")
    };
    assert_eq!(info.width, Some(320));
    assert!(fetched <= 2 * reader::BLOCK, "{fetched} bytes fetched");
}

#[test]
fn out_of_range_values_are_dropped() {
    let v = in_range(VideoInfo {
        container: "mp4".into(),
        duration_ms: Some(u64::MAX),
        width: Some(70_000),
        height: Some(10),
        recorded_at: Some(i64::MIN),
    });
    assert_eq!(
        (v.duration_ms, v.width, v.height, v.recorded_at),
        (None, None, None, None)
    );
}

#[test]
fn a_declared_length_past_the_end_reads_only_what_is_there() {
    let mut short = Cursor::new(vec![7u8; 10]);
    assert_eq!(read_exact_grow(&mut short, 32 << 20), None);
    let mut exact = Cursor::new(vec![7u8; 10]);
    assert_eq!(read_exact_grow(&mut exact, 4), Some(vec![7u8; 4]));
    // A crafted MP4 whose `moov` claims 30 MiB but holds 8 bytes.
    let mut crafted = Vec::new();
    crafted.extend_from_slice(&(30u32 << 20).to_be_bytes());
    crafted.extend_from_slice(b"moov");
    crafted.extend_from_slice(&[0u8; 8]);
    assert_eq!(
        probe(Cursor::new(crafted), "video/mp4"),
        AudioMetaResult::default()
    );
}
