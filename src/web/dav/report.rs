//! XML helpers shared by the CalDAV and CardDAV `REPORT` handlers.

use crate::xml::push_general_ref;
use quick_xml::Reader;
use quick_xml::events::Event;

/// Extract the local name of the REPORT's root element (e.g.
/// `calendar-query`, `addressbook-multiget`).
pub fn parse_report_element(body: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(body).ok()?;
    let mut reader = Reader::from_str(s);
    reader.config_mut().trim_text(true);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let local = e.local_name();
                let local = local.as_ref();
                // Skip the wrapper `<propfind>`-ish element; we want the first
                // element whose local name ends in `-query` or `-multiget`.
                if local.ends_with("-query") || local.ends_with("-multiget") {
                    return Some(local.to_string());
                }
            }
            Ok(Event::Eof) | Err(_) => return None,
            _ => {}
        }
    }
}

/// Cheap presence check: returns `true` iff the body contains `needle` (an
/// element's local name). Used to detect whether the client asked for the
/// `calendar-data` / `address-data` prop without fully parsing.
pub fn body_contains(body: &[u8], needle: &str) -> bool {
    std::str::from_utf8(body).is_ok_and(|s| s.contains(needle))
}

/// Pull every `<D:href>` (or `<href>`) value out of an XML body, in order.
pub fn extract_hrefs(body: &[u8]) -> Vec<String> {
    let Ok(s) = std::str::from_utf8(body) else {
        return Vec::new();
    };
    let mut reader = Reader::from_str(s);
    let mut current: Option<String> = None;
    let mut out = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.local_name().as_ref() == "href" => {
                current = Some(String::new());
            }
            Ok(Event::End(e)) if e.local_name().as_ref() == "href" => {
                if let Some(href) = current.take() {
                    let href = href.trim();
                    if !href.is_empty() {
                        out.push(href.to_string());
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(href) = current.as_mut() {
                    href.push_str(&t.xml10_content());
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if let Some(href) = current.as_mut() {
                    push_general_ref(href, &r);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_element_is_first_query_or_multiget() {
        let body = br#"<?xml version="1.0"?><C:calendar-multiget xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop xmlns:D="DAV:"/></C:calendar-multiget>"#;
        assert_eq!(
            parse_report_element(body).as_deref(),
            Some("calendar-multiget")
        );
        assert_eq!(parse_report_element(b"<D:propfind/>"), None);
        assert_eq!(parse_report_element(b"\xff"), None);
    }

    #[test]
    fn hrefs_keep_entities_and_inner_spaces() {
        let body = br#"<C:addressbook-multiget xmlns:D="DAV:">
            <D:href> /dav/a.vcf </D:href>
            <D:href>/dav/b&amp;c d.vcf</D:href>
            <href>/dav/caf&#233;.vcf</href>
            <D:href></D:href>
            <D:href>   </D:href>
        </C:addressbook-multiget>"#;
        assert_eq!(
            extract_hrefs(body),
            vec!["/dav/a.vcf", "/dav/b&c d.vcf", "/dav/café.vcf"]
        );
    }

    #[test]
    fn body_contains_matches_substring() {
        assert!(body_contains(b"<C:calendar-data/>", "calendar-data"));
        assert!(!body_contains(b"<D:prop/>", "calendar-data"));
    }
}
