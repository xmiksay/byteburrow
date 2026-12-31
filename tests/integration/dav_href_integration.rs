//! One href encoding for every DAV multistatus (#110): PROPPATCH and the
//! CalDAV/CardDAV REPORTs name a file exactly as PROPFIND does — percent-
//! encoded through `DavResponse::at` —, and a multiget resolves such an
//! encoded href back to the file — also one a client cached unencoded.
//! A collection is named with its trailing `/` by PROPPATCH too, and a
//! `*-query` of a collection that cannot be listed answers like a read.

use crate::common;

use axum::body::Body;
use axum::http::{HeaderName, Method, Request, StatusCode, header};
use common::*;

/// A name needing percent-encoding in a URL path.
const ODD: &str = "we#ird ?100%";
const ODD_ENCODED: &str = "we%23ird%20%3F100%25";

struct Fixture {
    db: sea_orm::DatabaseConnection,
    root: std::path::PathBuf,
    base: String,
    owner: String,
}

/// `cal/` holds `{ODD}.ics`, `book/` holds `{ODD}.vcf`, `raw/` holds
/// `a b.ics`, all owned by the caller.
async fn fixture() -> Fixture {
    let db = test_db().await.clone();
    let owner = make_user(&db, "href_owner", "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    for (dir, ext, body) in [
        ("cal", "ics", "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n"),
        ("book", "vcf", "BEGIN:VCARD\r\nEND:VCARD\r\n"),
    ] {
        std::fs::create_dir_all(root.join(dir)).expect("mkdir");
        std::fs::write(root.join(format!("{dir}/{ODD}.{ext}")), body).expect("write");
    }
    std::fs::create_dir_all(root.join("raw")).expect("mkdir");
    std::fs::write(
        root.join("raw/a b.ics"),
        "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
    )
    .expect("write");
    Fixture {
        base: format!("/dav/storage/{}", stor.id),
        owner: bearer(&db, &owner).await,
        root,
        db,
    }
}

impl Fixture {
    async fn dav(&self, method: &str, path: &str, depth: &str, body: &str) -> (StatusCode, String) {
        let req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).expect("method"))
            .uri(format!("{}/{path}", self.base))
            .header(header::AUTHORIZATION, &self.owner)
            .header(HeaderName::from_static("depth"), depth)
            .body(Body::from(body.to_string()))
            .expect("req");
        let (s, _, body) = send(full_app(&self.db), req).await;
        (s, body)
    }

    /// The href PROPFIND gives `path` (a file in a listed directory).
    async fn propfind_href(&self, dir: &str, file: &str) -> String {
        let (s, xml) = self.dav("PROPFIND", dir, "1", "").await;
        assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
        let href = format!("{}/{dir}/{file}", self.base);
        assert!(xml.contains(&format!("<D:href>{href}</D:href>")), "{xml}");
        href
    }
}

const PROPPATCH: &str = r#"<?xml version="1.0"?><D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><x:a xmlns:x="urn:x">1</x:a></D:prop></D:set></D:propertyupdate>"#;

fn hrefs(xml: &str) -> Vec<&str> {
    xml.split("<D:href>")
        .skip(1)
        .filter_map(|h| h.split_once("</D:href>").map(|(h, _)| h))
        .collect()
}

#[test]
fn proppatch_names_the_file_like_propfind() {
    runtime().block_on(async {
        let f = fixture().await;
        let href = f.propfind_href("cal", &format!("{ODD_ENCODED}.ics")).await;
        let (s, xml) = f
            .dav(
                "PROPPATCH",
                &format!("cal/{ODD_ENCODED}.ics"),
                "0",
                PROPPATCH,
            )
            .await;
        assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
        assert_eq!(hrefs(&xml), [href.as_str()], "{xml}");
        std::fs::remove_dir_all(&f.root).ok();
    });
}

#[test]
fn proppatch_names_a_collection_like_propfind() {
    runtime().block_on(async {
        let f = fixture().await;
        let (s, xml) = f.dav("PROPFIND", "cal", "0", "").await;
        assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
        let dir = format!("{}/cal/", f.base);
        assert_eq!(hrefs(&xml), [dir.as_str()], "{xml}");
        let (s, xml) = f.dav("PROPPATCH", "cal", "0", PROPPATCH).await;
        assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
        assert_eq!(hrefs(&xml), [dir.as_str()], "{xml}");
        // A missing resource has nothing to patch.
        let (s, _) = f.dav("PROPPATCH", "gone", "0", PROPPATCH).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        std::fs::remove_dir_all(&f.root).ok();
    });
}

#[test]
fn query_of_an_unlistable_collection_answers_like_a_read() {
    runtime().block_on(async {
        let f = fixture().await;
        let query = r#"<?xml version="1.0"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/></D:prop></C:calendar-query>"#;
        for path in ["gone", "raw/a%20b.ics"] {
            let (s, body) = f.dav("REPORT", path, "1", query).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{path}: {body}");
        }
        std::fs::remove_dir_all(&f.root).ok();
    });
}

#[test]
fn multiget_accepts_an_unencoded_href() {
    runtime().block_on(async {
        let f = fixture().await;
        let raw = format!("{}/raw/a b.ics", f.base);
        let multiget = format!(
            r#"<?xml version="1.0"?><C:calendar-multiget xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:calendar-data/></D:prop><D:href>{raw}</D:href></C:calendar-multiget>"#
        );
        let (s, xml) = f.dav("REPORT", "raw", "1", &multiget).await;
        assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
        // Answered with the canonical, encoded href.
        let href = format!("{}/raw/a%20b.ics", f.base);
        assert_eq!(hrefs(&xml), [href.as_str()], "{xml}");
        assert!(xml.contains("BEGIN:VCALENDAR"), "{xml}");
        assert!(!xml.contains("404"), "{xml}");
        std::fs::remove_dir_all(&f.root).ok();
    });
}

#[test]
fn caldav_and_carddav_reports_name_files_like_propfind() {
    runtime().block_on(async {
        let f = fixture().await;
        for (dir, ext, ns, report, data) in [
            ("cal", "ics", "caldav", "calendar", "calendar-data"),
            ("book", "vcf", "carddav", "addressbook", "address-data"),
        ] {
            let href = f
                .propfind_href(dir, &format!("{ODD_ENCODED}.{ext}"))
                .await;
            let query = format!(
                r#"<?xml version="1.0"?><C:{report}-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:{ns}"><D:prop><C:{data}/></D:prop></C:{report}-query>"#
            );
            let (s, xml) = f.dav("REPORT", dir, "1", &query).await;
            assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
            assert_eq!(hrefs(&xml), [href.as_str()], "{report}-query: {xml}");
            assert!(xml.contains("BEGIN:V"), "{xml}");

            // A multiget by that encoded href finds the file and answers
            // with the same href; one outside the storage is a 404 echoing
            // the client's href.
            let outside = format!("/dav/storage/00000000-0000-0000-0000-000000000000/x.{ext}");
            let multiget = format!(
                r#"<?xml version="1.0"?><C:{report}-multiget xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:{ns}"><D:prop><C:{data}/></D:prop><D:href>{href}</D:href><D:href>{outside}</D:href></C:{report}-multiget>"#
            );
            let (s, xml) = f.dav("REPORT", dir, "1", &multiget).await;
            assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
            assert_eq!(
                hrefs(&xml),
                [href.as_str(), outside.as_str()],
                "{report}-multiget: {xml}"
            );
            assert!(xml.contains("BEGIN:V"), "{xml}");
            assert_eq!(xml.matches("404").count(), 1, "{xml}");
        }
        std::fs::remove_dir_all(&f.root).ok();
    });
}
