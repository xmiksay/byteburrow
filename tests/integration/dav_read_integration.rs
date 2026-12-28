//! DAV GET/HEAD go through the shared Storage read API (ADR 0016 decision 7):
//! the same Range/206, ETag/304 and header behaviour as the raw routes.

use crate::common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::*;

#[test]
fn dav_get_honours_range_etag_and_head() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "davread", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        std::fs::write(root.join("note.txt"), "hello").expect("write");
        let uri = format!("/dav/storage/{}/note.txt", stor.id);
        let auth = basic(&owner.username, "pw");
        let req = |method: Method, extra: Option<(header::HeaderName, String)>| {
            let mut r = Request::builder()
                .method(method)
                .uri(&uri)
                .header(header::AUTHORIZATION, &auth);
            if let Some((k, v)) = extra {
                r = r.header(k, v);
            }
            r.body(Body::empty()).expect("req")
        };

        let (s, h, body) = send(full_app(&db), req(Method::GET, None)).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "hello"));
        assert_eq!(h[header::ACCEPT_RANGES], "bytes");
        assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");
        let etag = h[header::ETAG].to_str().expect("etag").to_string();

        let range = Some((header::RANGE, "bytes=1-2".to_string()));
        let (s, h, body) = send(full_app(&db), req(Method::GET, range)).await;
        assert_eq!((s, body.as_str()), (StatusCode::PARTIAL_CONTENT, "el"));
        assert_eq!(h[header::CONTENT_RANGE], "bytes 1-2/5");

        let cond = Some((header::IF_NONE_MATCH, etag.clone()));
        let (s, h, body) = send(full_app(&db), req(Method::GET, cond)).await;
        assert_eq!(s, StatusCode::NOT_MODIFIED);
        assert!(body.is_empty());
        assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");
        assert_eq!(h[header::ETAG], etag.as_str());

        let (s, h, body) = send(full_app(&db), req(Method::HEAD, None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.is_empty(), "HEAD has no body");
        assert_eq!(h[header::CONTENT_LENGTH], "5");
        assert_eq!(h[header::ETAG], etag.as_str());
        assert_eq!(h[header::CONTENT_TYPE], "text/plain");
    });
}
