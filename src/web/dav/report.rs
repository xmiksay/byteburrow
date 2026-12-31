//! The CalDAV and CardDAV `REPORT`s (`*-query`, `*-multiget`) and their XML
//! helpers: both dialects store one object per file, so one implementation
//! serves both, parameterised by an [`ObjectKind`]. Every response names its
//! object through [`DavResponse::at`], so a REPORT href is encoded exactly
//! like a PROPFIND href of the same file.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;

use crate::auth::Auth;
use crate::entity::entry::EntryType;
use crate::web::content::read_err;
use crate::web::{ApiError, AppState, require_storage_path_access, storage_path_access};
use crate::xml::push_general_ref;
use quick_xml::Reader;
use quick_xml::events::Event;

use super::mount::DavMount;
use super::util::{DavProp, DavResponse, multistatus};

/// The object resources a collection holds: CalDAV's `.ics` files or
/// CardDAV's `.vcf` files.
pub struct ObjectKind {
    /// File extension of an object, with the dot.
    pub extension: &'static str,
    pub content_type: &'static str,
    /// The property carrying an object's body when the REPORT asks for it.
    pub data_prop: &'static str,
}

/// `*-query`: every object resource directly inside the collection `path`
/// that a PROPFIND of it would list ([`crate::storage::Storage::list_visible`]
/// bounded by the caller's access: no symlink resolving outside the share,
/// no ignored names for a share-bounded caller — ADR 0016). Filters are not
/// evaluated (clients filter themselves). A collection that cannot be listed
/// answers like a read ([`read_err`]): missing or a file 404, a moved
/// storage 409.
pub async fn query(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    path: &str,
    body: &[u8],
    kind: &ObjectKind,
) -> Result<Response, ApiError> {
    let storage = &mount.storage;
    let access = storage_path_access(auth, &storage.model, path, false, &state.db).await?;
    let want_data = body_contains(body, kind.data_prop);
    let entries = storage
        .list_visible(path, &access)
        .await
        .map_err(read_err)?;
    let mut responses = Vec::new();
    for e in entries {
        if e.entry_type != EntryType::File || !e.path.ends_with(kind.extension) {
            continue;
        }
        let Ok(data) = storage.read_file(&e.path).await else {
            continue;
        };
        responses.push(DavResponse {
            props: object_props(kind, want_data.then_some(&data)),
            ..DavResponse::at(mount, &e.path, false)
        });
    }
    Ok(multistatus(&responses).into_response())
}

/// `*-multiget`: the objects at the listed `<href>`s, each authorized on its
/// own; one that is unreadable or not authorized is a `404` named by its
/// canonical href ([`DavResponse::at`]), one outside this mount (or the
/// collection itself) a `404` echoing the client's href — every requested
/// href gets a response (RFC 4791 §7.9).
pub async fn multiget(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    body: &[u8],
    kind: &ObjectKind,
) -> Result<Response, ApiError> {
    let storage = &mount.storage;
    let want_data = body_contains(body, kind.data_prop);
    let mut responses = Vec::new();
    for href in extract_hrefs(body) {
        let Some(path) = mount.path_of_href(&href).filter(|p| !p.is_empty()) else {
            responses.push(DavResponse {
                href,
                status: Some(StatusCode::NOT_FOUND),
                ..DavResponse::default()
            });
            continue;
        };
        let at = DavResponse::at(mount, &path, false);
        let allowed = require_storage_path_access(auth, &storage.model, &path, &state.db)
            .await
            .is_ok();
        let data = match allowed {
            true => storage.read_file(&path).await.ok(),
            false => None,
        };
        responses.push(match data {
            Some(data) => DavResponse {
                props: object_props(kind, want_data.then_some(&data)),
                ..at
            },
            None => DavResponse {
                status: Some(StatusCode::NOT_FOUND),
                ..at
            },
        });
    }
    Ok(multistatus(&responses).into_response())
}

/// An object's properties: its content type, and its body when asked for.
fn object_props(kind: &ObjectKind, data: Option<&Vec<u8>>) -> Vec<DavProp> {
    let mut props = vec![DavProp::text("getcontenttype", kind.content_type)];
    if let Some(data) = data {
        props.push(DavProp::text(
            kind.data_prop,
            String::from_utf8_lossy(data).into_owned(),
        ));
    }
    props
}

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
