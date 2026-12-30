//! DIDL-Lite (ADR 0022): the containers and items a `Browse` answers with,
//! every value escaped. Items carry one `res` — the media URL with its
//! size, duration, resolution and `protocolInfo` — and, when the content
//! has thumbnails, `upnp:albumArtURI`.

use quick_xml::escape::escape;

/// DLNA flags of a streamed file: byte ranges (`OP=01`), not converted
/// (`CI=0`), DLNA 1.5 with streaming and background transfer.
pub const STREAM_FLAGS: &str =
    "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000";
/// The same for an image (interactive and background transfer).
pub const IMAGE_FLAGS: &str =
    "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=00f00000000000000000000000000000";

/// The `contentFeatures.dlna.org` value (the fourth `protocolInfo` field)
/// of a file of `mime`.
pub fn features(mime: &str) -> &'static str {
    if mime.starts_with("image/") {
        IMAGE_FLAGS
    } else {
        STREAM_FLAGS
    }
}

/// One object of a `Browse` result.
#[derive(Debug, Clone, PartialEq)]
pub enum Object {
    Container(Container),
    Item(Box<Item>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Container {
    pub id: String,
    pub parent: String,
    pub title: String,
    pub class: &'static str,
    pub child_count: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    pub id: String,
    pub parent: String,
    pub title: String,
    pub class: &'static str,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub genre: Option<String>,
    pub track: Option<i32>,
    /// `dc:date`, ISO 8601.
    pub date: Option<String>,
    pub album_art: Option<String>,
    pub url: String,
    pub mime: String,
    pub size: i64,
    pub duration_ms: Option<i64>,
    pub resolution: Option<(i32, i32)>,
}

/// `H:MM:SS.mmm`, the DIDL-Lite duration form.
pub fn duration(ms: i64) -> String {
    let ms = ms.max(0);
    format!(
        "{}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// Whether XML 1.0 allows `c` in a document at all.
fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && !matches!(c, '\u{FFFE}' | '\u{FFFF}'))
}

/// `value` as XML text: characters XML 1.0 forbids (control characters a
/// file name may carry) replaced by U+FFFD, the rest escaped — one bad name
/// must not make a whole result unparseable.
pub fn xml(value: &str) -> std::borrow::Cow<'_, str> {
    if value.chars().all(xml_char) {
        return escape(value);
    }
    let clean: String = value
        .chars()
        .map(|c| if xml_char(c) { c } else { '\u{FFFD}' })
        .collect();
    std::borrow::Cow::Owned(escape(clean.as_str()).into_owned())
}

fn element(out: &mut String, name: &str, value: Option<&str>) {
    if let Some(v) = value {
        out.push_str(&format!("<{name}>{}</{name}>", xml(v)));
    }
}

/// A `DIDL-Lite` document of `objects`.
pub fn document(objects: &[Object]) -> String {
    let mut out = String::from(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
         xmlns:dlna=\"urn:schemas-dlna-org:metadata-1-0/\">",
    );
    for object in objects {
        match object {
            Object::Container(c) => container(&mut out, c),
            Object::Item(i) => item(&mut out, i),
        }
    }
    out.push_str("</DIDL-Lite>");
    out
}

fn container(out: &mut String, c: &Container) {
    let count = c
        .child_count
        .map(|n| format!(" childCount=\"{n}\""))
        .unwrap_or_default();
    out.push_str(&format!(
        "<container id=\"{}\" parentID=\"{}\" restricted=\"1\" searchable=\"0\"{count}>",
        xml(c.id.as_str()),
        xml(c.parent.as_str())
    ));
    element(out, "dc:title", Some(&c.title));
    element(out, "upnp:class", Some(c.class));
    out.push_str("</container>");
}

fn item(out: &mut String, i: &Item) {
    out.push_str(&format!(
        "<item id=\"{}\" parentID=\"{}\" restricted=\"1\">",
        xml(i.id.as_str()),
        xml(i.parent.as_str())
    ));
    element(out, "dc:title", Some(&i.title));
    element(out, "upnp:class", Some(i.class));
    element(out, "dc:creator", i.artist.as_deref());
    element(out, "upnp:artist", i.artist.as_deref());
    element(out, "upnp:album", i.album.as_deref());
    element(out, "upnp:genre", i.genre.as_deref());
    let track = i.track.map(|t| t.to_string());
    element(out, "upnp:originalTrackNumber", track.as_deref());
    element(out, "dc:date", i.date.as_deref());
    element(out, "upnp:albumArtURI", i.album_art.as_deref());
    let mut attrs = format!(
        " protocolInfo=\"http-get:*:{}:{}\" size=\"{}\"",
        xml(i.mime.as_str()),
        features(&i.mime),
        i.size
    );
    if let Some(ms) = i.duration_ms {
        attrs.push_str(&format!(" duration=\"{}\"", duration(ms)));
    }
    if let Some((w, h)) = i.resolution {
        attrs.push_str(&format!(" resolution=\"{w}x{h}\""));
    }
    out.push_str(&format!("<res{attrs}>{}</res></item>", xml(i.url.as_str())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_use_the_didl_form() {
        assert_eq!(duration(0), "0:00:00.000");
        assert_eq!(duration(3_723_004), "1:02:03.004");
    }

    #[test]
    fn containers_and_items_are_escaped_didl() {
        let doc = document(&[
            Object::Container(Container {
                id: "music/artists/A%26B".into(),
                parent: "music/artists".into(),
                title: "A&B <live>".into(),
                class: "object.container.person.musicArtist",
                child_count: Some(2),
            }),
            Object::Item(Box::new(Item {
                id: "i:1".into(),
                parent: "music/tracks".into(),
                title: "\"Song\"".into(),
                class: "object.item.audioItem.musicTrack",
                artist: Some("A&B".into()),
                track: Some(4),
                url: "http://h:1/media/1".into(),
                mime: "audio/mpeg".into(),
                size: 99,
                duration_ms: Some(61_500),
                resolution: None,
                ..Default::default()
            })),
        ]);
        assert!(
            doc.starts_with("<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\"")
        );
        assert!(doc.contains("<container id=\"music/artists/A%26B\" parentID=\"music/artists\" restricted=\"1\" searchable=\"0\" childCount=\"2\"><dc:title>A&amp;B &lt;live&gt;</dc:title>"), "{doc}");
        assert!(
            doc.contains("<dc:title>&quot;Song&quot;</dc:title>"),
            "{doc}"
        );
        assert!(doc.contains("<upnp:artist>A&amp;B</upnp:artist>"), "{doc}");
        assert!(
            doc.contains("<upnp:originalTrackNumber>4</upnp:originalTrackNumber>"),
            "{doc}"
        );
        assert!(doc.contains(&format!(
            "<res protocolInfo=\"http-get:*:audio/mpeg:{STREAM_FLAGS}\" size=\"99\" duration=\"0:01:01.500\">http://h:1/media/1</res>"
        )), "{doc}");
        assert!(!doc.contains("albumArtURI"), "{doc}");
        assert!(doc.ends_with("</DIDL-Lite>"));
    }

    #[test]
    fn characters_xml_forbids_are_replaced() {
        assert_eq!(xml("a\u{1}b\u{1b}c\td&"), "a\u{FFFD}b\u{FFFD}c\td&amp;");
        assert_eq!(xml("plain"), "plain");
        let doc = document(&[Object::Container(Container {
            id: "d:1".into(),
            parent: "0".into(),
            title: "bad\u{0}name\u{FFFF}".into(),
            class: "object.container",
            child_count: None,
        })]);
        assert!(
            doc.contains("<dc:title>bad\u{FFFD}name\u{FFFD}</dc:title>"),
            "{doc}"
        );
        assert!(!doc.chars().any(|c| !xml_char(c)));
    }

    #[test]
    fn images_get_interactive_flags() {
        assert_eq!(features("image/jpeg"), IMAGE_FLAGS);
        assert_eq!(features("video/mp4"), STREAM_FLAGS);
    }
}
