use super::*;
use crate::entity::storage;
use axum::http::{HeaderValue, StatusCode};
use axum::response::IntoResponse;
use uuid::Uuid;

fn store() -> Storage {
    Storage::new(storage::Model {
        id: Uuid::from_u128(7),
        name: "Family".into(),
        description: None,
        path: "/nonexistent".into(),
        default_user: Uuid::from_u128(1),
        default_group: Uuid::from_u128(1),
        ignore_patterns: String::new(),
        ..Default::default()
    })
}

fn status(e: ApiError) -> StatusCode {
    e.into_response().status()
}

const ROOT: &str = "/remote.php/dav/files/alice";

fn dest(value: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(H_DESTINATION, HeaderValue::from_str(value).expect("header"));
    h
}

#[test]
fn gateway_hrefs_match_the_storage_url() {
    let m = DavMount::gateway(store());
    let id = "00000000-0000-0000-0000-000000000007";
    assert_eq!(m.href("", true), format!("/dav/storage/{id}/"));
    assert_eq!(
        m.href("a b/c.jpg", false),
        format!("/dav/storage/{id}/a%20b/c.jpg")
    );
    assert_eq!(m.href("dir", true), format!("/dav/storage/{id}/dir/"));
}

#[test]
fn nextcloud_hrefs_strip_the_share_prefix() {
    let m = DavMount::nextcloud(store(), ROOT, "Family Photos", "shared/2024");
    assert_eq!(m.storage_path(""), "shared/2024");
    assert_eq!(m.storage_path("x/y.jpg"), "shared/2024/x/y.jpg");
    assert_eq!(
        m.href("shared/2024", true),
        "/remote.php/dav/files/alice/Family%20Photos/"
    );
    assert_eq!(
        m.href("shared/2024/x.jpg", false),
        "/remote.php/dav/files/alice/Family%20Photos/x.jpg"
    );
    // A sibling that merely shares the string prefix is not stripped.
    assert_eq!(
        m.href("shared/20245", false),
        "/remote.php/dav/files/alice/Family%20Photos/shared/20245"
    );
}

#[test]
fn nextcloud_destination_stays_in_the_mount() {
    let m = DavMount::nextcloud(store(), ROOT, "Family", "");
    assert_eq!(
        m.destination(&dest(
            "https://h/remote.php/dav/files/alice/Family/a%20b/x.jpg"
        ))
        .expect("inside"),
        "a b/x.jpg"
    );
    let top = m
        .destination(&dest("/remote.php/dav/files/alice/Renamed"))
        .expect_err("top level");
    assert_eq!(status(top), StatusCode::FORBIDDEN);
    let other = m
        .destination(&dest("/remote.php/dav/files/alice/Other/x.jpg"))
        .expect_err("other folder");
    assert_eq!(status(other), StatusCode::BAD_REQUEST);
    let outside = m
        .destination(&dest("/remote.php/dav/files/bob/Family/x.jpg"))
        .expect_err("other user");
    assert_eq!(status(outside), StatusCode::BAD_REQUEST);
    assert!(m.destination(&HeaderMap::new()).is_err());
}

#[test]
fn split_virtual_refuses_the_top_level() {
    assert_eq!(
        split_virtual("/remote.php/webdav/S/a/b", "/remote.php/webdav").expect("below"),
        ("S", "a/b")
    );
    for top in [
        "/remote.php/webdav",
        "/remote.php/webdav/",
        "/remote.php/webdav/S/",
    ] {
        let e = split_virtual(top, "/remote.php/webdav").expect_err(top);
        assert_eq!(status(e), StatusCode::FORBIDDEN, "{top}");
    }
    assert!(split_virtual("/remote.php/webdavX/S/a", "/remote.php/webdav").is_err());
}

#[test]
fn join_handles_empty_sides() {
    assert_eq!(join("", "a"), "a");
    assert_eq!(join("p/", ""), "p");
    assert_eq!(join("/p", "/a/"), "p/a");
}

#[test]
fn hrefs_map_back_to_their_storage_paths() {
    let g = DavMount::gateway(store());
    let id = "00000000-0000-0000-0000-000000000007";
    for path in ["cal/we#ird ?100%.ics", "a b/c.vcf"] {
        assert_eq!(g.path_of_href(&g.href(path, false)).as_deref(), Some(path));
    }
    assert_eq!(
        g.path_of_href(&format!("https://h/dav/storage/{id}/x%20y.ics"))
            .as_deref(),
        Some("x y.ics")
    );
    assert_eq!(
        g.path_of_href(&format!("/dav/storage/{id}/")).as_deref(),
        Some("")
    );
    // Raw characters a URI cannot hold are taken as themselves.
    for (raw, path) in [("a b/c d.ics", "a b/c d.ics"), ("ž {x}.vcf", "ž {x}.vcf")] {
        assert_eq!(
            g.path_of_href(&format!("/dav/storage/{id}/{raw}"))
                .as_deref(),
            Some(path)
        );
    }
    for outside in [
        "/dav/storage/00000000-0000-0000-0000-000000000008/x.ics",
        "/dav/storage/00000000-0000-0000-0000-0000000000071/x.ics",
        "/dav/storage/00000000-0000-0000-0000-000000000007/../x.ics",
        "not a uri",
    ] {
        assert_eq!(g.path_of_href(outside), None, "{outside}");
    }
    let n = DavMount::nextcloud(store(), ROOT, "Family Photos", "shared");
    assert_eq!(
        n.path_of_href("/remote.php/dav/files/alice/Family%20Photos/a.jpg")
            .as_deref(),
        Some("shared/a.jpg")
    );
}
