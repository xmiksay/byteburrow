//! Audio tags and properties via `lofty` (MP3, FLAC, Ogg, Opus, WAV, AIFF,
//! MP4/M4A, AAC, APE, WavPack, …).

use std::io::{Read, Seek};

use lofty::config::ParseOptions;
use lofty::picture::{Picture, PictureType};
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::Tag;

use crate::api::{AudioTags, MAX_NUMBER, clean_text};

/// The tags and properties of an audio file; `None` when `lofty` does not
/// recognise or cannot parse it.
pub(super) fn tags<R: Read + Seek>(reader: R) -> Option<AudioTags> {
    let file = read(reader)?;
    let duration = file.properties().duration().as_millis();
    let mut out = AudioTags {
        duration_ms: u64::try_from(duration).ok().filter(|ms| *ms > 0),
        ..Default::default()
    };
    let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) else {
        return Some(out);
    };
    let text = |v: Option<std::borrow::Cow<'_, str>>| v.and_then(|v| clean_text(&v));
    out.title = text(tag.title());
    out.artist = text(tag.artist());
    out.album = text(tag.album());
    out.genre = text(tag.genre());
    out.album_artist = tag.get_string(ItemKey::AlbumArtist).and_then(clean_text);
    out.track = number(tag.track());
    out.disc = number(tag.disk());
    out.year = year(tag);
    out.has_cover = file.tags().iter().any(|t| !t.pictures().is_empty());
    Some(out)
}

/// The embedded cover art of an audio file — the front cover, else the
/// first picture —, as stored (JPEG or PNG, usually).
pub fn cover<R: Read + Seek>(reader: R) -> Option<Vec<u8>> {
    let file = read(reader)?;
    let pictures: Vec<&Picture> = file.tags().iter().flat_map(Tag::pictures).collect();
    pictures
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| pictures.first())
        .map(|p| p.data().to_vec())
}

fn read<R: Read + Seek>(reader: R) -> Option<lofty::file::TaggedFile> {
    // Pictures are read for `has_cover` too: `read_cover_art(false)` drops
    // them without a trace, and no format-independent marker is left
    // (cost noted in docs/dlna.md, RSS).
    let options = ParseOptions::new().read_cover_art(true);
    let probe = Probe::new(reader).options(options).guess_file_type().ok()?;
    match probe.read() {
        Ok(file) => Some(file),
        Err(e) => {
            tracing::info!(error = %e, "the audio file does not parse, no tags");
            None
        }
    }
}

fn number(n: Option<u32>) -> Option<u32> {
    n.filter(|n| (1..=MAX_NUMBER).contains(n))
}

/// The recording year: the tag's date, else a leading four-digit `Year`.
fn year(tag: &Tag) -> Option<i32> {
    let from_date = tag.date().map(|d| i32::from(d.year));
    let from_text = || {
        let raw = tag.get_string(ItemKey::Year)?;
        raw.get(..4)?.parse::<i32>().ok()
    };
    from_date
        .or_else(from_text)
        .filter(|y| (1..=9999).contains(y))
}
