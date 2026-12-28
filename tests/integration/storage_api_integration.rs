//! The storage API of ADR 0016 (issue #90): JSON routes take the path as a
//! `?path=` query, raw bytes keep it in the URL with every segment
//! percent-encoded. File names with `#`, `?`, `%` and spaces round-trip
//! through both, and the shared read-API response builder implements Range
//! (206/416), ETag + If-None-Match (304), If-Range and `?download=1`
//! (`Content-Disposition: attachment` — the Download-button fix).

use crate::common;
use uuid::Uuid;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use common::*;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

const NAME: &str = "a #?% b.txt";

/// `encodeURIComponent` per segment, as the frontend URL helper does.
fn raw_path(path: &str) -> String {
    path.split('/')
        .map(|s| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

/// `URLSearchParams` encoding of `?path=`.
fn query(path: &str) -> String {
    form_urlencoded::Serializer::new(String::new())
        .append_pair("path", path)
        .finish()
}

struct Fixture {
    db: sea_orm::DatabaseConnection,
    auth: String,
    id: Uuid,
    root: std::path::PathBuf,
}

async fn fixture() -> Fixture {
    let db = test_db().await.clone();
    let owner = make_user(&db, "api", "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    Fixture {
        auth: bearer(&db, &owner).await,
        id: stor.id,
        root,
        db,
    }
}

impl Fixture {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        headers: &[(header::HeaderName, &str)],
        body: Body,
    ) -> (StatusCode, HeaderMap, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, &self.auth);
        for (k, v) in headers {
            req = req.header(k, *v);
        }
        send(full_app(&self.db), req.body(body).expect("request")).await
    }

    async fn json(&self, method: Method, uri: &str, body: serde_json::Value) -> StatusCode {
        let ct = [(header::CONTENT_TYPE, "application/json")];
        self.call(method, uri, &ct, Body::from(body.to_string()))
            .await
            .0
    }

    fn raw(&self, path: &str) -> String {
        format!("/api/storage/{}/raw/{}", self.id, raw_path(path))
    }

    fn entries(&self, path: &str) -> String {
        format!("/api/storage/{}/entries?{}", self.id, query(path))
    }
}

#[test]
fn special_names_round_trip_through_json_and_raw_routes() {
    runtime().block_on(async {
        let f = fixture().await;
        let dir = "d #?% x";
        let file = format!("{dir}/{NAME}");
        let create = format!("/api/storage/{}/entries", f.id);
        let s = f
            .json(
                Method::POST,
                &create,
                serde_json::json!({"path": dir, "entry_type": "Directory"}),
            )
            .await;
        assert_eq!(s, StatusCode::OK);

        let (s, _, _) = f
            .call(Method::PUT, &f.raw(&file), &[], Body::from("payload"))
            .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(f.root.join(&file)).expect("on disk"),
            "payload"
        );

        let (s, _, body) = f
            .call(Method::GET, &f.entries(dir), &[], Body::empty())
            .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let listing: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(listing["path"], dir);
        assert_eq!(listing["entries"][0]["path"], file.as_str());

        let (s, _, body) = f.call(Method::GET, &f.raw(&file), &[], Body::empty()).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "payload"));

        let renamed = format!("{dir}/b %23 ?.txt");
        let s = f
            .json(
                Method::PATCH,
                &f.entries(&file),
                serde_json::json!({"path": renamed}),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        assert!(f.root.join(&renamed).exists());

        let (s, _, _) = f
            .call(Method::DELETE, &f.entries(&renamed), &[], Body::empty())
            .await;
        assert_eq!(s, StatusCode::OK);
        assert!(!f.root.join(&renamed).exists());
    });
}

#[test]
fn raw_route_implements_range_etag_and_download() {
    runtime().block_on(async {
        let f = fixture().await;
        std::fs::write(f.root.join(NAME), "0123456789").expect("write");
        let uri = f.raw(NAME);

        let (s, h, body) = f.call(Method::GET, &uri, &[], Body::empty()).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "0123456789"));
        assert_eq!(h[header::CONTENT_TYPE], "text/plain");
        assert_eq!(h[header::CONTENT_LENGTH], "10");
        assert_eq!(h[header::ACCEPT_RANGES], "bytes");
        assert!(h.contains_key(header::LAST_MODIFIED));
        // Access-controlled bytes: never in a shared cache, revalidated.
        assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");
        assert_eq!(
            h[header::CONTENT_DISPOSITION],
            "inline; filename=\"a #?% b.txt\"; filename*=UTF-8''a%20#%3F%25%20b.txt"
        );
        let etag = h[header::ETAG].to_str().expect("etag").to_string();

        let (s, h, body) = f
            .call(
                Method::GET,
                &uri,
                &[(header::IF_NONE_MATCH, &etag)],
                Body::empty(),
            )
            .await;
        assert_eq!((s, body.as_str()), (StatusCode::NOT_MODIFIED, ""));
        assert_eq!(h[header::ETAG], etag.as_str());
        assert_eq!(h[header::CACHE_CONTROL], "private, no-cache");

        let (s, h, body) = f
            .call(
                Method::GET,
                &uri,
                &[(header::RANGE, "bytes=2-4")],
                Body::empty(),
            )
            .await;
        assert_eq!((s, body.as_str()), (StatusCode::PARTIAL_CONTENT, "234"));
        assert_eq!(h[header::CONTENT_RANGE], "bytes 2-4/10");
        assert_eq!(h[header::CONTENT_LENGTH], "3");

        let (s, _, body) = f
            .call(
                Method::GET,
                &uri,
                &[(header::RANGE, "bytes=-3")],
                Body::empty(),
            )
            .await;
        assert_eq!((s, body.as_str()), (StatusCode::PARTIAL_CONTENT, "789"));

        let (s, h, _) = f
            .call(
                Method::GET,
                &uri,
                &[(header::RANGE, "bytes=10-")],
                Body::empty(),
            )
            .await;
        assert_eq!(s, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(h[header::CONTENT_RANGE], "bytes */10");

        // A stale If-Range validator gets the whole (changed) file.
        let stale = [
            (header::RANGE, "bytes=0-1"),
            (header::IF_RANGE, "\"stale\""),
        ];
        let (s, _, body) = f.call(Method::GET, &uri, &stale, Body::empty()).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "0123456789"));

        let (s, h, body) = f.call(Method::HEAD, &uri, &[], Body::empty()).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, ""));
        assert_eq!(h[header::CONTENT_LENGTH], "10");

        // The Download button: `?download=1` → attachment with the name.
        let (s, h, body) = f
            .call(
                Method::GET,
                &format!("{uri}?download=1"),
                &[],
                Body::empty(),
            )
            .await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "0123456789"));
        let cd = h[header::CONTENT_DISPOSITION].to_str().expect("cd");
        assert!(
            cd.starts_with("attachment; filename=\"a #?% b.txt\""),
            "{cd}"
        );

        let (s, _, _) = f
            .call(Method::GET, &f.raw("missing.txt"), &[], Body::empty())
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        std::fs::create_dir_all(f.root.join("dir")).expect("mkdir");
        let (s, _, _) = f.call(Method::GET, &f.raw("dir"), &[], Body::empty()).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "a directory has no bytes");
    });
}

#[test]
fn listing_errors_are_404_and_400_and_hash_takes_a_query() {
    runtime().block_on(async {
        let f = fixture().await;
        std::fs::write(f.root.join("f.txt"), "x").expect("write");
        let (s, _, _) = f
            .call(Method::GET, &f.entries("nope"), &[], Body::empty())
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = f
            .call(Method::GET, &f.entries("f.txt"), &[], Body::empty())
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // The removed verb routes are gone.
        for old in [
            "list",
            "show/f.txt",
            "update/f.txt",
            "create/x",
            "remove/f.txt",
        ] {
            let uri = format!("/api/storage/{}/{old}", f.id);
            let (s, _, _) = f.call(Method::GET, &uri, &[], Body::empty()).await;
            assert!(
                matches!(s, StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED),
                "{old}: {s}"
            );
        }
    });
}
