//! Shared `quick-xml` text helpers.
//!
//! Since quick-xml 0.38 an entity or character reference inside text
//! (`a &amp; b`, `&#233;`) is reported as its own `Event::GeneralRef`, between
//! plain `Event::Text` fragments, instead of being unescaped into the text.
//! Parsers therefore accumulate text across `Text` *and* `GeneralRef` events
//! and must not trim per fragment (that would eat the spaces around an
//! entity) — trim the accumulated value instead.

use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::BytesRef;

/// Append the text a `&name;` / `&#N;` reference stands for. Unknown
/// (non-predefined) entities are dropped, as quick-xml's old `unescape`
/// rejected them too.
pub fn push_general_ref(out: &mut String, reference: &BytesRef<'_>) {
    if let Ok(Some(ch)) = reference.resolve_char_ref() {
        out.push(ch);
    } else if let Some(text) = resolve_predefined_entity(&reference.xml10_content()) {
        out.push_str(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quick_xml::Reader;
    use quick_xml::events::Event;

    fn text_of(xml: &str) -> String {
        let mut reader = Reader::from_str(xml);
        let mut out = String::new();
        loop {
            match reader.read_event().expect("valid xml") {
                Event::Text(t) => out.push_str(&t.xml10_content()),
                Event::GeneralRef(r) => push_general_ref(&mut out, &r),
                Event::Eof => return out,
                _ => {}
            }
        }
    }

    #[test]
    fn resolves_predefined_entities_and_char_refs() {
        assert_eq!(
            text_of("<a>x &amp; y &lt;&gt;&quot;&apos; caf&#233; &#x41;</a>"),
            "x & y <>\"' café A"
        );
    }

    #[test]
    fn drops_unknown_entities() {
        assert_eq!(text_of("<a>a&nbsp;b</a>"), "ab");
    }
}
