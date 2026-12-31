//! ContentDirectory object ids (ADR 0022): a small grammar, so an id says
//! what to look up and nothing else is reachable. Entries are named by
//! their opaque ids, never by a path; tag values (artist, album, genre) are
//! percent-encoded, an unknown one is `-`. Anything that does not parse —
//! or is not in its canonical form — is no object at all.

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use uuid::Uuid;

/// A tag value of a library container: `None` = unknown (no tag).
pub type Tag = Option<String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectId {
    Root,
    /// The root folder of an exported storage.
    Storage(Uuid),
    /// A directory entry.
    Dir(Uuid),
    /// A file entry.
    Item(Uuid),
    Photos,
    PhotoYear(i32),
    PhotoMonth(i32, u32),
    PhotosUndated,
    Music,
    Artists,
    Artist(Tag),
    ArtistAlbum(Tag, Tag),
    Albums,
    /// An album of the Albums view: its album artist (the album artist tag,
    /// else the track artist) and its name. The unknown album is one,
    /// whoever the artist: `Album(None, None)`.
    Album(Tag, Tag),
    Genres,
    Genre(Tag),
    Tracks,
    Movies,
    MoviesAll,
    MoviesByDate,
    MovieYear(i32),
}

fn tag(t: &Tag) -> String {
    match t {
        None => "-".into(),
        Some(v) => utf8_percent_encode(v, NON_ALPHANUMERIC).to_string(),
    }
}

/// A tag segment back; `None` when it is not in [`tag`]'s form.
fn parse_tag(s: &str) -> Option<Tag> {
    if s == "-" {
        return Some(None);
    }
    let value = percent_decode_str(s).decode_utf8().ok()?.into_owned();
    let canonical = Some(value.clone());
    (!value.is_empty() && tag(&canonical) == s).then_some(canonical)
}

/// A year segment: four digits, 1..=9999.
pub(crate) fn year(s: &str) -> Option<i32> {
    let y: i32 = s.parse().ok()?;
    (s.len() == 4 && (1..=9999).contains(&y)).then_some(y)
}

fn uuid(s: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(s).ok()?;
    (id.hyphenated().to_string() == s).then_some(id)
}

impl ObjectId {
    pub fn parse(s: &str) -> Option<Self> {
        use ObjectId::*;
        if let Some((kind, id)) = s.split_once(':') {
            let id = uuid(id)?;
            return match kind {
                "s" => Some(Storage(id)),
                "d" => Some(Dir(id)),
                "i" => Some(Item(id)),
                _ => None,
            };
        }
        let parts: Vec<&str> = s.split('/').collect();
        Some(match parts.as_slice() {
            ["0"] => Root,
            ["photos"] => Photos,
            ["photos", "undated"] => PhotosUndated,
            ["photos", y] => PhotoYear(year(y)?),
            ["photos", y, m] => {
                let month: u32 = m.parse().ok()?;
                if m.len() != 2 || !(1..=12).contains(&month) {
                    return None;
                }
                PhotoMonth(year(y)?, month)
            }
            ["music"] => Music,
            ["music", "artists"] => Artists,
            ["music", "artists", a] => Artist(parse_tag(a)?),
            ["music", "artists", a, b] => ArtistAlbum(parse_tag(a)?, parse_tag(b)?),
            ["music", "albums"] => Albums,
            ["music", "albums", a, b] => match (parse_tag(a)?, parse_tag(b)?) {
                (Some(_), None) => return None,
                (a, b) => Album(a, b),
            },
            ["music", "genres"] => Genres,
            ["music", "genres", g] => Genre(parse_tag(g)?),
            ["music", "tracks"] => Tracks,
            ["movies"] => Movies,
            ["movies", "all"] => MoviesAll,
            ["movies", "date"] => MoviesByDate,
            ["movies", "date", y] => MovieYear(year(y)?),
            _ => return None,
        })
    }

    /// The parent's id — `None` for the root and the objects whose parent
    /// needs a lookup (entries).
    pub fn parent(&self) -> Option<ObjectId> {
        use ObjectId::*;
        Some(match self {
            Root | Dir(_) | Item(_) => return None,
            Storage(_) | Photos | Music | Movies => Root,
            PhotoYear(_) | PhotosUndated => Photos,
            PhotoMonth(y, _) => PhotoYear(*y),
            Artists | Albums | Genres | Tracks => Music,
            Artist(_) => Artists,
            ArtistAlbum(a, _) => Artist(a.clone()),
            Album(..) => Albums,
            Genre(_) => Genres,
            MoviesAll | MoviesByDate => Movies,
            MovieYear(_) => MoviesByDate,
        })
    }
}

impl std::fmt::Display for ObjectId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use ObjectId::*;
        match self {
            Root => write!(f, "0"),
            Storage(id) => write!(f, "s:{id}"),
            Dir(id) => write!(f, "d:{id}"),
            Item(id) => write!(f, "i:{id}"),
            Photos => write!(f, "photos"),
            PhotoYear(y) => write!(f, "photos/{y:04}"),
            PhotoMonth(y, m) => write!(f, "photos/{y:04}/{m:02}"),
            PhotosUndated => write!(f, "photos/undated"),
            Music => write!(f, "music"),
            Artists => write!(f, "music/artists"),
            Artist(a) => write!(f, "music/artists/{}", tag(a)),
            ArtistAlbum(a, b) => write!(f, "music/artists/{}/{}", tag(a), tag(b)),
            Albums => write!(f, "music/albums"),
            Album(a, b) => write!(f, "music/albums/{}/{}", tag(a), tag(b)),
            Genres => write!(f, "music/genres"),
            Genre(g) => write!(f, "music/genres/{}", tag(g)),
            Tracks => write!(f, "music/tracks"),
            Movies => write!(f, "movies"),
            MoviesAll => write!(f, "movies/all"),
            MoviesByDate => write!(f, "movies/date"),
            MovieYear(y) => write!(f, "movies/date/{y:04}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ObjectId::*;
    use super::*;

    #[test]
    fn every_id_round_trips() {
        let id = Uuid::from_u128(0x1234);
        let a = Some("AC/DC: Live 100%".to_string());
        for obj in [
            Root,
            Storage(id),
            Dir(id),
            Item(id),
            Photos,
            PhotoYear(2021),
            PhotoMonth(2021, 6),
            PhotosUndated,
            Music,
            Artists,
            Artist(a.clone()),
            Artist(None),
            ArtistAlbum(a.clone(), None),
            Albums,
            Album(a.clone(), Some("-".into())),
            Album(None, Some("x".into())),
            Album(None, None),
            Genres,
            Genre(Some("Hip Hop".into())),
            Tracks,
            Movies,
            MoviesAll,
            MoviesByDate,
            MovieYear(1999),
        ] {
            let s = obj.to_string();
            assert_eq!(ObjectId::parse(&s), Some(obj.clone()), "{s}");
            assert!(!s.contains("..") && s.split('/').count() <= 4, "{s}");
        }
        assert_eq!(Artist(a).to_string().matches('/').count(), 2);
    }

    #[test]
    fn anything_else_is_no_object() {
        for bad in [
            "",
            "-1",
            "00",
            "x:00000000-0000-0000-0000-000000000001",
            "s:not-a-uuid",
            "s:00000000000000000000000000000001",
            "photos/21",
            "photos/2021/6",
            "photos/2021/13",
            "photos/2021/06/01",
            "music/artists/a b",
            "music/artists/%41",
            "music/artists/",
            "music/artists/%FF",
            "movies/date/0000",
            "../etc/passwd",
            "music/genres/x/y",
            "music/albums/x",
            "music/albums/x/-",
        ] {
            assert_eq!(ObjectId::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn parents_lead_back_to_the_root() {
        let mut obj = ArtistAlbum(Some("x".into()), None);
        let mut hops = 0;
        while let Some(parent) = obj.parent() {
            obj = parent;
            hops += 1;
        }
        assert_eq!((obj, hops), (Root, 4));
        assert_eq!(Item(Uuid::nil()).parent(), None);
    }
}
