//! #119: a file's content type is detected once at write time
//! (`storage::detect`: magic bytes decide the family, the extension only
//! refines it), stored in `entry.content_type` and read by the listings,
//! the raw download, DAV and the thumbnail queueing; a name never claims a
//! format whose magic bytes are missing (an unread file only shows a
//! display hint by its name, never stored); a worker that cannot decode a
//! queued image completes the task with no thumbnails.

use crate::common;
use crate::worker_ws_integration::new_worker;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{entry, task, thumbnail};
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use common::image::{bmp, jpeg_with_exif};
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};

/// A TIFF header followed by a unique salt (a camera RAW reads the same).
fn tiff() -> Vec<u8> {
    [&b"II*\0\x08\0\0\0"[..], uniq().as_bytes()].concat()
}

/// An ISO-BMFF file of major brand `heic` (an iPhone photo's start).
fn heic() -> Vec<u8> {
    let mut out = 24u32.to_be_bytes().to_vec();
    out.extend_from_slice(b"ftypheic\0\0\0\0mif1heic");
    out.extend_from_slice(uniq().as_bytes());
    out
}

async fn row(db: &DatabaseConnection, storage: &Storage, path: &str) -> entry::Model {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage.model.id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
        .unwrap_or_else(|| panic!("no row at {path}"))
}

async fn thumbnails_task(db: &DatabaseConnection, hash: &[u8]) -> Option<task::Model> {
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(queue::KIND_THUMBNAILS))
        .one(db)
        .await
        .expect("query task")
}

/// Put `bytes` at `path`; the stored content type and whether a
/// `thumbnails` task was queued.
async fn put(
    db: &DatabaseConnection,
    storage: &Storage,
    path: &str,
    bytes: &[u8],
) -> (String, bool) {
    let row = storage.put_bytes(db, path, bytes).await.expect("put");
    let queued = thumbnails_task(db, &Sha256::digest(bytes)).await.is_some();
    (row.content_type.expect("a file is typed"), queued)
}

async fn call(
    db: &DatabaseConnection,
    method: &str,
    uri: &str,
    headers: &[(header::HeaderName, String)],
    body: Vec<u8>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut req = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).expect("method"))
        .uri(uri);
    for (name, value) in headers {
        req = req.header(name, value);
    }
    send(full_app(db), req.body(Body::from(body)).expect("request")).await
}

#[test]
fn magic_bytes_decide_the_family_and_the_name_only_refines_it() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ctype", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor);
        let jpeg = [jpeg_with_exif(), uniq().into()].concat();
        for (path, bytes, want, queued) in [
            ("misnamed.txt", jpeg.clone(), "image/jpeg", true),
            ("raw.NEF", tiff(), "image/x-nikon-nef", false),
            ("raw.dng", tiff(), "image/x-adobe-dng", false),
            ("scan", tiff(), "image/tiff", true),
            ("plain.tif", tiff(), "image/tiff", true),
            ("phone.mp4", heic(), "image/heic", false),
            ("notes.txt", uniq().into_bytes(), "text/plain", false),
            (
                "noext",
                uniq().into_bytes(),
                "application/octet-stream",
                false,
            ),
            // An image name over text: the missing signature proves it is
            // no image, so the name does not count and nothing is queued.
            (
                "fake.png",
                uniq().into_bytes(),
                "application/octet-stream",
                false,
            ),
            ("empty.jpg", Vec::new(), "application/octet-stream", false),
        ] {
            assert_eq!(
                put(db, &storage, path, &bytes).await,
                (want.to_string(), queued),
                "{path}"
            );
        }
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn svg_and_stl_are_told_by_their_content_on_write() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ctsvg", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor);
        let svg = format!(
            "<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"><!-- {} --></svg>",
            uniq()
        );
        // A binary STL: 80-byte header, 2 triangles of 50 bytes.
        let mut stl = uniq().into_bytes();
        stl.resize(80, 0);
        stl.extend_from_slice(&2u32.to_le_bytes());
        stl.resize(84 + 2 * 50, 7);
        let ascii = format!("solid {}\n facet normal 0 0 1\n", uniq());
        for (path, bytes, want) in [
            ("drawing.svg", svg.clone().into_bytes(), "image/svg+xml"),
            ("drawing.xml", svg.into_bytes(), "image/svg+xml"),
            ("part.stl", stl.clone(), "model/stl"),
            ("part.bin", stl, "application/octet-stream"),
            ("mesh.txt", ascii.into_bytes(), "model/stl"),
            ("fake.svg", uniq().into_bytes(), "application/octet-stream"),
            ("fake.stl", uniq().into_bytes(), "application/octet-stream"),
        ] {
            assert_eq!(put(db, &storage, path, &bytes).await.0, want, "{path}");
        }
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn an_uploaded_misnamed_jpeg_is_served_and_listed_as_one() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ctup", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let id = stor.id;
        let auth = [(header::AUTHORIZATION, bearer(db, &owner).await)];
        let jpeg = [jpeg_with_exif(), uniq().into()].concat();
        let uri = format!("/api/storage/{id}/raw/docs/photo.txt");
        let (status, _, body) = call(db, "PUT", &uri, &auth, jpeg.clone()).await;
        assert!(status.is_success(), "{status} {body}");
        let storage = Storage::new(stor);
        let stored = row(db, &storage, "docs/photo.txt").await;
        assert_eq!(stored.content_type.as_deref(), Some("image/jpeg"));
        let hash = Sha256::digest(&jpeg).to_vec();
        assert!(thumbnails_task(db, &hash).await.is_some(), "queued by bytes");

        let list = format!("/api/storage/{id}/entries?path=docs");
        let (status, _, body) = call(db, "GET", &list, &auth, Vec::new()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let listing: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(listing["entries"][0]["content_type"], "image/jpeg", "{body}");

        let (status, headers, _) = call(db, "GET", &uri, &auth, Vec::new()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");

        let dav = [(header::AUTHORIZATION, app_password_basic(db, &owner).await)];
        let depth = |d: &str| [dav[0].clone(), (header::HeaderName::from_static("depth"), d.into())];
        let propfind = br#"<?xml version="1.0"?><D:propfind xmlns:D="DAV:"><D:prop><D:getcontenttype/></D:prop></D:propfind>"#;
        for (path, d) in [("docs/photo.txt", "0"), ("docs", "1")] {
            let uri = format!("/dav/storage/{id}/{path}");
            let (status, _, xml) = call(db, "PROPFIND", &uri, &depth(d), propfind.to_vec()).await;
            assert_eq!(status, StatusCode::MULTI_STATUS, "{xml}");
            assert!(xml.contains("image/jpeg") && !xml.contains("text/plain"), "{xml}");
        }
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn renames_and_copies_retype_and_requeue_consistently() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ctren", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor);
        let bytes = tiff();
        let hash = Sha256::digest(&bytes).to_vec();
        assert_eq!(
            put(db, &storage, "a.nef", &bytes).await,
            ("image/x-nikon-nef".into(), false)
        );
        let typed = |path: &'static str| {
            let storage = storage.clone();
            async move { row(db, &storage, path).await.content_type }
        };

        storage
            .rename(db, "a.nef", "a.dat", false)
            .await
            .expect("rename");
        assert_eq!(typed("a.dat").await.as_deref(), Some("image/tiff"));
        assert!(thumbnails_task(db, &hash).await.is_some(), "a TIFF now");

        storage
            .rename(db, "a.dat", "b.DAT", false)
            .await
            .expect("rename");
        assert_eq!(typed("b.DAT").await.as_deref(), Some("image/tiff"));
        storage
            .rename(db, "b.DAT", "b.nef", false)
            .await
            .expect("rename");
        assert_eq!(typed("b.nef").await.as_deref(), Some("image/x-nikon-nef"));

        // A copy is typed from its own bytes under its new name.
        let other = tiff();
        let other_hash = Sha256::digest(&other).to_vec();
        put(db, &storage, "c.dng", &other).await;
        assert!(thumbnails_task(db, &other_hash).await.is_none());
        storage
            .copy(db, "c.dng", "c.tiff", false)
            .await
            .expect("copy");
        assert_eq!(typed("c.tiff").await.as_deref(), Some("image/tiff"));
        assert_eq!(typed("c.dng").await.as_deref(), Some("image/x-adobe-dng"));
        assert!(
            thumbnails_task(db, &other_hash).await.is_some(),
            "the copy is a TIFF"
        );
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn a_file_changed_outside_is_retyped_by_its_rehash() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ctrh", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor);
        let image = bmp(8, 8, &Sha256::digest(uniq().as_bytes()));
        std::fs::write(root.join("outside.bin"), &image).expect("write");
        storage.scan(db, "").await.expect("scan");
        let untyped = row(db, &storage, "outside.bin").await;
        assert_eq!(untyped.content_type, None, "typed once hashed");
        run_task(db, &[], queue::KIND_HASH, &untyped.id.to_string()).await;
        let hashed = row(db, &storage, "outside.bin").await;
        assert_eq!(hashed.content_type.as_deref(), Some("image/bmp"));
        let hash = hashed.hash.expect("hashed");
        assert!(thumbnails_task(db, &hash).await.is_some());
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn an_undecodable_image_completes_with_no_thumbnails() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ctnone", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor);
        // A JPEG signature over garbage: typed and queued as a JPEG.
        let bytes = [&b"\xFF\xD8\xFF"[..], uniq().as_bytes()].concat();
        let hash = Sha256::digest(&bytes).to_vec();
        assert_eq!(
            put(db, &storage, "corrupt.jpg", &bytes).await,
            ("image/jpeg".into(), true)
        );
        let (w, token) = new_worker(db, &format!("ctnone-{}", uniq())).await;
        let queued = thumbnails_task(db, &hash).await.expect("queued");
        let mut claimed = queue::claim(db, &[queue::KIND_THUMBNAILS], Some(&[queued.id]), 1)
            .await
            .expect("claim");
        let mut am: task::ActiveModel = claimed.remove(0).into();
        am.worker_id = Set(Some(w.id));
        let task = am.update(db).await.expect("lease to worker");

        let headers = [
            (header::AUTHORIZATION, format!("Bearer {token}")),
            (header::CONTENT_TYPE, "application/json".to_string()),
        ];
        let uri = format!("/api/worker/tasks/{}/result", task.id);
        let post = |body: &'static str| call(db, "POST", &uri, &headers, body.into());
        let (status, _, _) = post(r#"{"v":3,"kind":"thumbnails","none":false}"#).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "renditions go as multipart"
        );
        let (status, _, _) = post(r#"{"v":3,"kind":"metadata"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "not a metadata task");
        let (status, _, body) = post(r#"{"v":3,"kind":"thumbnails","none":true}"#).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let done = thumbnails_task(db, &hash).await.expect("task");
        assert_eq!(done.status, "done");
        let presence = thumbnail::Entity::find_by_id(hash.clone()).one(db).await;
        assert!(presence.expect("query").is_none(), "no thumbnail row");
        let (status, _, _) = post(r#"{"v":3,"kind":"thumbnails","none":true}"#).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "a finished task");
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn a_hashed_file_without_a_type_is_retyped_by_the_next_scan() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ctnull", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor);
        let jpeg = [jpeg_with_exif(), uniq().into()].concat();
        storage.put_bytes(db, "old.txt", &jpeg).await.expect("put");
        // A row indexed before `entry.content_type` existed.
        let mut am: entry::ActiveModel = row(db, &storage, "old.txt").await.into();
        am.content_type = Set(None);
        let untyped = am.update(db).await.expect("null the type");

        let summary = storage.scan(db, "").await.expect("scan");
        assert_eq!(summary.queued, 1, "an untyped file counts as changed");
        run_task(db, &[], queue::KIND_HASH, &untyped.id.to_string()).await;
        let typed = row(db, &storage, "old.txt").await;
        assert_eq!(typed.content_type.as_deref(), Some("image/jpeg"));
        assert_eq!(storage.scan(db, "").await.expect("scan").queued, 0);
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn a_file_changed_on_disk_is_not_shown_with_its_old_type() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ctstale", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let id = stor.id;
        let storage = Storage::new(stor);
        let jpeg = [jpeg_with_exif(), uniq().into()].concat();
        storage.put_bytes(db, "d/x.txt", &jpeg).await.expect("put");
        // Rewritten outside ByteBurrow; its re-hash has not run yet.
        std::fs::write(root.join("d/x.txt"), b"plain text now").expect("write");

        let auth = [(header::AUTHORIZATION, bearer(db, &owner).await)];
        let list = format!("/api/storage/{id}/entries?path=d");
        let (status, _, body) = call(db, "GET", &list, &auth, Vec::new()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let listing: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(
            listing["entries"][0]["content_type"], "text/plain",
            "{body}"
        );

        let raw = format!("/api/storage/{id}/raw/d/x.txt");
        let (status, headers, _) = call(db, "GET", &raw, &auth, Vec::new()).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .expect("ascii")
                .starts_with("text/plain"),
            "{headers:?}"
        );
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn an_unindexed_file_is_listed_by_its_name_hint_but_never_stored_by_it() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ctunidx", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let id = stor.id;
        let storage = Storage::new(stor);
        // Written outside ByteBurrow and never scanned: no row, no bytes read.
        let text = uniq();
        std::fs::create_dir_all(root.join("u")).expect("mkdir");
        std::fs::write(root.join("u/foto.jpg"), &text).expect("write");
        std::fs::write(root.join("u/notes.txt"), b"plain text").expect("write");

        let auth = [(header::AUTHORIZATION, bearer(db, &owner).await)];
        let list = &format!("/api/storage/{id}/entries?path=u");
        let auth = &auth;
        let listed = |name: &'static str| async move {
            let (status, _, body) = call(db, "GET", list, auth, Vec::new()).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let listing: serde_json::Value = serde_json::from_str(&body).expect("json");
            listing["entries"]
                .as_array()
                .expect("entries")
                .iter()
                .find(|e| e["path"].as_str().is_some_and(|p| p.ends_with(name)))
                .map(|e| e["content_type"].clone())
        };
        let hint = Some(serde_json::Value::from("image/jpeg"));
        assert_eq!(listed("foto.jpg").await, hint, "the name hint, unread");
        assert_eq!(listed("notes.txt").await, Some("text/plain".into()));

        // Scanned but not hashed yet: a row with no stored type, still the hint.
        storage.scan(db, "").await.expect("scan");
        let unread = row(db, &storage, "u/foto.jpg").await;
        assert_eq!(unread.content_type, None, "the hint is never stored");
        assert_eq!(listed("foto.jpg").await, hint);
        let dav = [
            (header::AUTHORIZATION, app_password_basic(db, &owner).await),
            (header::HeaderName::from_static("depth"), "1".into()),
        ];
        let propfind = br#"<?xml version="1.0"?><D:propfind xmlns:D="DAV:"><D:prop><D:getcontenttype/></D:prop></D:propfind>"#;
        let uri = format!("/dav/storage/{id}/u");
        let (status, _, xml) = call(db, "PROPFIND", &uri, &dav, propfind.to_vec()).await;
        assert_eq!(status, StatusCode::MULTI_STATUS, "{xml}");
        assert!(xml.contains("image/jpeg"), "{xml}");

        // Its bytes read: stored strictly, no thumbnails task from the name.
        run_task(db, &[], queue::KIND_HASH, &unread.id.to_string()).await;
        let hashed = row(db, &storage, "u/foto.jpg").await;
        assert_eq!(
            hashed.content_type.as_deref(),
            Some("application/octet-stream")
        );
        let hash = hashed.hash.expect("hashed");
        assert!(thumbnails_task(db, &hash).await.is_none(), "never queued");
        assert_eq!(
            listed("foto.jpg").await,
            Some("application/octet-stream".into())
        );
        std::fs::remove_dir_all(root).ok();
    });
}
