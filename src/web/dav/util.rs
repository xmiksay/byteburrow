//! Shared WebDAV plumbing: XML (de)serialization for `PROPFIND`/`PROPPATCH`
//! and the `207 Multi-Status` response body. The lock manager is in `lock.rs`.
//!
//! These are the protocol-level primitives; the `webdav`, `caldav`, and
//! `carddav` modules layer protocol-specific behavior on top.

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};

// ---------------------------------------------------------------------------
// PROPFIND request parsing
// ---------------------------------------------------------------------------

/// Subset of a WebDAV `prop` element we know how to report.
///
/// Per RFC 4918 §9.1, `PROPFIND` with no body (or `<allprop/>`) must return
/// all dead+live properties; `<propname/>` returns property names only; an
/// explicit `<prop>` returns just those listed. We parse the request body
/// leniently — anything we don't recognize is ignored, and an unrecognized
/// body is treated as `<allprop/>`.
#[derive(Debug, Default, Clone)]
pub struct PropFind {
    /// `true` when the request asked for all properties (default).
    pub allprop: bool,
    /// `true` when the request asked for property names only.
    pub propname: bool,
    /// The properties requested via `<prop>`, as `(namespace URI, local
    /// name)`; an unbound namespace counts as `DAV:` (lenient clients send
    /// `<getetag/>` without one). The ones not served get a `404` propstat
    /// (RFC 4918 §9.1).
    pub requested: Vec<(String, String)>,
}

impl PropFind {
    /// Parse a `PROPFIND` request body. An empty/invalid body yields `allprop`.
    pub fn parse(body: &[u8]) -> Self {
        let body_str = match std::str::from_utf8(body) {
            Ok(s) => s.trim(),
            Err(_) => return Self::allprop(),
        };
        if body_str.is_empty() {
            return Self::allprop();
        }

        use quick_xml::NsReader;
        use quick_xml::events::Event;
        use quick_xml::name::ResolveResult;

        let mut reader = NsReader::from_str(body_str);
        reader.config_mut().trim_text(true);

        let mut pf = Self::allprop();
        let mut in_prop = false; // inside `<prop>`
        let mut depth_propname = false;

        loop {
            match reader.read_resolved_event() {
                Ok((ns, Event::Empty(e))) | Ok((ns, Event::Start(e))) => {
                    let local = e.local_name().as_ref().to_string();
                    match local.as_str() {
                        "allprop" => pf.allprop = true,
                        "propname" => {
                            pf.propname = true;
                            pf.allprop = false;
                            depth_propname = true;
                        }
                        "prop" => {
                            if !depth_propname {
                                pf.allprop = false;
                                in_prop = true;
                            }
                        }
                        _ if in_prop => {
                            let ns = match ns {
                                ResolveResult::Bound(ns) => ns.as_ref().to_string(),
                                _ => DAV_NS.to_string(),
                            };
                            pf.requested.push((ns, local));
                        }
                        _ => {}
                    }
                }
                Ok((_, Event::End(e))) => {
                    if e.local_name().as_ref() == "prop" {
                        in_prop = false;
                    }
                }
                Ok((_, Event::Eof)) => break,
                Err(_) => return Self::allprop(),
                _ => {}
            }
        }

        pf
    }

    const fn allprop() -> Self {
        Self {
            allprop: true,
            propname: false,
            requested: Vec::new(),
        }
    }

    /// Whether the `DAV:` property `prop` should be reported: `allprop`, or
    /// asked for in `DAV:` — the same name in another namespace is not it
    /// (it gets a `404` propstat from [`Self::missing`] instead).
    pub fn wants(&self, prop: &str) -> bool {
        self.allprop || self.wants_ns(DAV_NS, prop)
    }

    /// Whether the property `ns`:`local` was asked for by name (never
    /// implied by `allprop`: the `oc:`/`nc:` extensions are reported only
    /// on request, as Nextcloud does).
    pub fn wants_ns(&self, ns: &str, local: &str) -> bool {
        self.requested.iter().any(|(n, l)| n == ns && l == local)
    }

    /// The explicitly requested properties `props` does not carry.
    pub fn missing(&self, props: &[DavProp]) -> Vec<(String, String)> {
        self.requested
            .iter()
            .filter(|(ns, local)| !props.iter().any(|p| p.is(ns, local)))
            .cloned()
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Multi-Status (207) response
// ---------------------------------------------------------------------------

/// A single `<response>` entry inside a `207 Multi-Status` body.
#[derive(Debug, Clone, Default)]
pub struct DavResponse {
    pub href: String,
    /// `Ok` carries a vec of (propname, value, escaped?) entries; `Err`
    /// carries a list of failed propnames with a status code.
    pub props: Vec<DavProp>,
    /// HTTP status for the resource as a whole (when there's no per-prop
    /// breakdown, e.g. COPY/MOVE results).
    pub status: Option<StatusCode>,
    /// Requested properties this resource does not have: a `404` propstat.
    pub missing: Vec<(String, String)>,
}

impl DavResponse {
    /// The response naming storage path `path` of `mount` — the one way a
    /// storage-backed multistatus (PROPFIND, PROPPATCH, CalDAV and CardDAV
    /// `REPORT`) writes an href: absolute and percent-encoded
    /// ([`DavMount::href`]; a name with `#`, `?`, `%` or a space survives as
    /// one URL path), a collection ending in `/`. [`multistatus`] then
    /// XML-escapes it.
    pub fn at(mount: &super::mount::DavMount, path: &str, collection: bool) -> Self {
        Self {
            href: mount.href(path, collection),
            ..Self::default()
        }
    }
}

/// The WebDAV property namespace.
pub const DAV_NS: &str = "DAV:";
/// The `oc:` (ownCloud) property namespace the Nextcloud clients use.
pub const OC_NS: &str = "http://owncloud.org/ns";
/// The `nc:` (Nextcloud) property namespace.
pub const NC_NS: &str = "http://nextcloud.org/ns";

#[derive(Debug, Clone)]
pub struct DavProp {
    /// Local name in `DAV:`, or `oc:`/`nc:`-prefixed for those namespaces.
    pub name: &'static str,
    pub value: String,
    /// Render the value as raw XML (already-escaped elements) rather than as
    /// text content. Used for structured props like `<resourcetype>`.
    pub raw: bool,
}

impl DavProp {
    pub fn text(name: &'static str, value: impl Into<String>) -> Self {
        Self {
            name,
            value: value.into(),
            raw: false,
        }
    }
    pub fn raw(name: &'static str, value: impl Into<String>) -> Self {
        Self {
            name,
            value: value.into(),
            raw: true,
        }
    }

    /// The element name as written: `D:` added for a `DAV:` property.
    fn qualified(&self) -> String {
        if self.name.contains(':') {
            self.name.to_string()
        } else {
            format!("D:{}", self.name)
        }
    }

    /// Whether this is the property `ns`:`local`.
    fn is(&self, ns: &str, local: &str) -> bool {
        let (prefix, name) = self.name.split_once(':').unwrap_or(("D", self.name));
        let uri = match prefix {
            "oc" => OC_NS,
            "nc" => NC_NS,
            _ => DAV_NS,
        };
        uri == ns && name == local
    }
}

/// Render a list of [`DavResponse`]s as a `text/xml` `207 Multi-Status` body.
pub fn multistatus(responses: &[DavResponse]) -> (StatusCode, HeaderMap, String) {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <D:multistatus xmlns:D=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" \
         xmlns:nc=\"http://nextcloud.org/ns\">",
    );
    for r in responses {
        out.push_str("<D:response>");
        // href must be XML-escaped
        out.push_str("<D:href>");
        push_escaped(&mut out, &r.href, true);
        out.push_str("</D:href>");

        if !r.props.is_empty() {
            out.push_str("<D:propstat><D:prop>");
            for p in &r.props {
                let name = p.qualified();
                out.push('<');
                out.push_str(&name);
                out.push('>');
                if p.raw {
                    out.push_str(&p.value);
                } else {
                    push_escaped(&mut out, &p.value, false);
                }
                out.push_str("</");
                out.push_str(&name);
                out.push('>');
            }
            out.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>");
        }
        if !r.missing.is_empty() {
            out.push_str("<D:propstat><D:prop>");
            for (ns, local) in &r.missing {
                // Each in its own namespace declaration: any namespace a
                // client asks for can be echoed back.
                out.push_str("<x:");
                push_escaped(&mut out, local, true);
                out.push_str(" xmlns:x=\"");
                push_escaped(&mut out, ns, true);
                out.push_str("\"/>");
            }
            out.push_str("</D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat>");
        }
        if let Some(st) = r.status {
            out.push_str(&format!(
                "<D:status>HTTP/1.1 {} {}</D:status>",
                st.as_u16(),
                st.canonical_reason().unwrap_or("")
            ));
        }
        out.push_str("</D:response>");
    }
    out.push_str("</D:multistatus>");

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    (StatusCode::MULTI_STATUS, headers, out)
}

/// Minimal XML-escape into `out`. `is_attr` also escapes quotes.
fn push_escaped(out: &mut String, s: &str, is_attr: bool) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if is_attr => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn propfind_empty_body_is_allprop() {
        let pf = PropFind::parse(b"");
        assert!(pf.allprop);
        assert!(!pf.propname);
    }

    #[test]
    fn propfind_propname() {
        let body = br#"<?xml version="1.0"?>
            <D:propfind xmlns:D="DAV:"><D:propname/></D:propfind>"#;
        let pf = PropFind::parse(body);
        assert!(pf.propname);
        assert!(!pf.allprop);
    }

    #[test]
    fn propfind_specific_props() {
        let body = br#"<?xml version="1.0"?>
            <D:propfind xmlns:D="DAV:">
              <D:prop>
                <D:displayname/>
                <D:getcontentlength/>
              </D:prop>
            </D:propfind>"#;
        let pf = PropFind::parse(body);
        assert!(!pf.allprop);
        assert!(pf.wants("displayname"));
        assert!(pf.wants("getcontentlength"));
        assert!(!pf.wants("resourcetype"));
    }

    #[test]
    fn a_prop_is_served_or_missing_never_both() {
        // `<getetag/>` without a namespace counts as DAV:; `x:getlastmodified`
        // is another property that merely shares the local name.
        let body = br#"<?xml version="1.0"?>
            <D:propfind xmlns:D="DAV:" xmlns:x="urn:x">
              <D:prop><getetag/><x:getlastmodified/><D:displayname/></D:prop>
            </D:propfind>"#;
        let pf = PropFind::parse(body);
        assert!(pf.wants("getetag"));
        assert!(!pf.wants("getlastmodified"));
        let props = vec![
            DavProp::text("getetag", "\"e\""),
            DavProp::text("displayname", "a"),
        ];
        assert_eq!(
            pf.missing(&props),
            vec![("urn:x".to_string(), "getlastmodified".to_string())]
        );
    }

    #[test]
    fn multistatus_renders() {
        let r = DavResponse {
            href: "/dav/storage/1/foo".to_string(),
            props: vec![
                DavProp::text("displayname", "foo"),
                DavProp::raw("resourcetype", ""),
            ],
            status: None,
            missing: Vec::new(),
        };
        let (_, _, xml) = multistatus(&[r]);
        assert!(xml.contains("<D:href>/dav/storage/1/foo</D:href>"));
        assert!(xml.contains("<D:displayname>foo</D:displayname>"));
        assert!(xml.contains("<D:status>HTTP/1.1 200 OK</D:status>"));
    }

    #[test]
    fn xml_escape_in_href() {
        let r = DavResponse {
            href: "/dav/storage/1/a&b<c".to_string(),
            props: vec![],
            status: None,
            missing: Vec::new(),
        };
        let (_, _, xml) = multistatus(&[r]);
        assert!(xml.contains("&amp;b&lt;c"));
    }
}
