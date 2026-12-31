//! Every door serves an S3 storage like a local one (ADR 0021, ADR 0015
//! decision 2): REST raw upload/download with Range, DAV PUT/GET, a public
//! share link, the Nextcloud chunked upload (chunks in the bucket, never on
//! local disk), FTP `STOR` and the worker content endpoint. An empty folder
//! made through any door is a row only — no marker object in the bucket
//! (on the fake a marker would be a directory on disk).

use crate::common::ftp::{login, make_drop, put, start};
use crate::common::nextcloud::{CHUNKS_PROPFIND, nc_request};
use crate::common::s3::FakeS3;
use crate::common::*;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{entry, task};
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};

fn req(
    method: Method,
    uri: &str,
    auth: &str,
    extra: &[(header::HeaderName, &str)],
    body: Body,
) -> Request<Body> {
    let mut r = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, auth);
    for (k, v) in extra {
        r = r.header(k, *v);
    }
    r.body(body).expect("request")
}

async fn row(
    db: &sea_orm::DatabaseConnection,
    storage_id: uuid::Uuid,
    path: &str,
) -> Option<entry::Model> {
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
}

#[test]
fn rest_dav_and_public_links_serve_s3_content() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let owner = make_user(db, "s3door", "pw").await;
        let stor = s3.make_storage(db, &owner, "doors").await;
        let auth = bearer(db, &owner).await;

        // REST raw PUT, GET, Range, download.
        let raw = format!("/api/storage/{}/raw/notes/hello.txt", stor.id);
        let (s, _, body) = send(
            full_app(db),
            req(Method::PUT, &raw, &auth, &[], Body::from("hello world")),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            s3.object("doors/notes/hello.txt").as_deref(),
            Some(&b"hello world"[..])
        );
        let (s, h, body) = send(
            full_app(db),
            req(Method::GET, &raw, &auth, &[], Body::empty()),
        )
        .await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "hello world"));
        assert_eq!(h[header::ACCEPT_RANGES], "bytes");
        let etag = h[header::ETAG].to_str().expect("etag").to_string();
        let range = [(header::RANGE, "bytes=6-10")];
        let (s, h, body) = send(
            full_app(db),
            req(Method::GET, &raw, &auth, &range, Body::empty()),
        )
        .await;
        assert_eq!((s, body.as_str()), (StatusCode::PARTIAL_CONTENT, "world"));
        assert_eq!(h[header::CONTENT_RANGE], "bytes 6-10/11");
        let inm = [(header::IF_NONE_MATCH, etag.as_str())];
        let (s, _, _) = send(
            full_app(db),
            req(Method::GET, &raw, &auth, &inm, Body::empty()),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_MODIFIED);
        let dl = format!("{raw}?download=1");
        let (s, h, _) = send(
            full_app(db),
            req(Method::GET, &dl, &auth, &[], Body::empty()),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            h[header::CONTENT_DISPOSITION]
                .to_str()
                .expect("cd")
                .starts_with("attachment")
        );

        // DAV PUT and GET (with Range), MKCOL, MOVE.
        let dav_auth = basic(&owner.username, "pw");
        let dav = format!("/dav/storage/{}/dav/file.txt", stor.id);
        let (s, _, _) = send(
            full_app(db),
            req(
                Method::from_bytes(b"MKCOL").unwrap(),
                &format!("/dav/storage/{}/dav", stor.id),
                &dav_auth,
                &[],
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        assert!(row(db, stor.id, "dav").await.expect("dav").is_directory());
        assert!(!s3.is_dir("doors/dav"), "no marker");

        // REST mkdir: an empty folder lists and stats from its row.
        let (s, _, body) = send(
            full_app(db),
            req(
                Method::POST,
                &format!("/api/storage/{}/entries", stor.id),
                &auth,
                &[(header::CONTENT_TYPE, "application/json")],
                Body::from(r#"{"path":"empty/inner","entry_type":"Directory"}"#),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(!s3.is_dir("doors/empty"), "no marker");
        let (s, _, body) = send(
            full_app(db),
            req(
                Method::GET,
                &format!("/api/storage/{}/entries?path=empty", stor.id),
                &auth,
                &[],
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(body.contains("inner"), "{body}");
        let (s, _, _) = send(
            full_app(db),
            req(Method::PUT, &dav, &dav_auth, &[], Body::from("dav bytes")),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let range = [(header::RANGE, "bytes=4-8")];
        let (s, _, body) = send(
            full_app(db),
            req(Method::GET, &dav, &dav_auth, &range, Body::empty()),
        )
        .await;
        assert_eq!((s, body.as_str()), (StatusCode::PARTIAL_CONTENT, "bytes"));
        let dest = format!("http://localhost/dav/storage/{}/dav/moved.txt", stor.id);
        let (s, _, _) = send(
            full_app(db),
            req(
                Method::from_bytes(b"MOVE").unwrap(),
                &dav,
                &dav_auth,
                &[(
                    header::HeaderName::from_static("destination"),
                    dest.as_str(),
                )],
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(
            s3.object("doors/dav/moved.txt").as_deref(),
            Some(&b"dav bytes"[..])
        );
        assert!(s3.object("doors/dav/file.txt").is_none());
        let propfind = format!("/dav/storage/{}/dav", stor.id);
        let (s, _, xml) = send(
            full_app(db),
            req(
                Method::from_bytes(b"PROPFIND").unwrap(),
                &propfind,
                &dav_auth,
                &[(header::HeaderName::from_static("depth"), "1")],
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::MULTI_STATUS, "{xml}");
        assert!(
            xml.contains("moved.txt") && !xml.contains("file.txt"),
            "{xml}"
        );

        // A public link on the folder.
        let token = public_share(db, &stor, "notes", false).await;
        let get = Request::get(format!("/s/{token}/hello.txt"))
            .body(Body::empty())
            .expect("req");
        let (s, _, body) = send(full_app(db), get).await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "hello world"));
        let index = Request::get(format!("/s/{token}/"))
            .body(Body::empty())
            .expect("req");
        let (s, _, html) = send(full_app(db), index).await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains("hello.txt"), "{html}");

        // Scanning an S3 storage is refused with a reason.
        let scan = format!("/api/storage/{}/scan", stor.id);
        let (s, _, body) = send(
            full_app(db),
            req(Method::POST, &scan, &auth, &[], Body::empty()),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(body.contains("S3"), "{body}");
    });
}

#[test]
fn nextcloud_chunked_upload_keeps_its_chunks_in_the_bucket() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let user = make_user(db, "s3nc", "pw").await;
        let stor = s3.make_storage(db, &user, "nc").await;
        let auth = app_password_basic(db, &user).await;
        let app = full_app(db);
        let folder = format!("/remote.php/dav/files/{}/{}/", user.username, stor.name);

        // A plain PUT.
        let (s, _, text) = send(
            app.clone(),
            nc_request(
                "PUT",
                &format!("{folder}Camera/IMG_1.jpg"),
                Some(&auth),
                &[],
                Body::from(vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2]),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{text}");
        assert!(s3.object("nc/Camera/IMG_1.jpg").is_some());
        let (s, _, text) = send(
            app.clone(),
            nc_request(
                "MKCOL",
                &format!("{folder}Empty"),
                Some(&auth),
                &[],
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{text}");
        assert!(row(db, stor.id, "Empty").await.expect("row").is_directory());
        assert!(!s3.is_dir("nc/Empty"), "no marker");

        // Chunked: MKCOL, two chunks, PROPFIND, MOVE .file.
        let uploads = format!("/remote.php/dav/uploads/{}/abc123", user.username);
        let dest = format!("http://localhost:3000{folder}Camera/VID_1.mp4");
        let (s, _, text) = send(
            app.clone(),
            nc_request(
                "MKCOL",
                &uploads,
                Some(&auth),
                &[("destination", &dest)],
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{text}");
        // Made a day ago: each chunk touches it, as on disk, so a long
        // upload still receiving chunks is not swept.
        let dir = format!("nc/.byteburrow-upload-nc-{}-abc123", user.id);
        let created = s3.bucket_dir().join(&dir).join(".created");
        let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(25 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&created)
            .expect("open .created")
            .set_modified(day_ago)
            .expect("backdate .created");
        let chunk1 = vec![1u8; 6 * 1024 * 1024];
        let chunk2 = b"tail".to_vec();
        let total = (chunk1.len() + chunk2.len()).to_string();
        for (i, chunk) in [&chunk1, &chunk2].into_iter().enumerate() {
            let (s, _, text) = send(
                app.clone(),
                nc_request(
                    "PUT",
                    &format!("{uploads}/{:06}", i + 1),
                    Some(&auth),
                    &[("destination", &dest), ("oc-total-length", &total)],
                    Body::from(chunk.clone()),
                ),
            )
            .await;
            assert_eq!(s, StatusCode::CREATED, "chunk {i}: {text}");
        }
        let touched = std::fs::metadata(&created)
            .and_then(|m| m.modified())
            .expect(".created mtime");
        assert!(touched > day_ago + std::time::Duration::from_secs(24 * 3600));
        assert_eq!(
            s3.object(&format!("{dir}/000002")).as_deref(),
            Some(&b"tail"[..]),
            "chunks live in the bucket"
        );
        let (s, _, xml) = send(
            app.clone(),
            nc_request(
                "PROPFIND",
                &uploads,
                Some(&auth),
                &[("depth", "1")],
                Body::from(CHUNKS_PROPFIND),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::MULTI_STATUS);
        assert!(xml.contains(&format!("{uploads}/000002")), "{xml}");
        // The hidden prefix is no entry: not listed anywhere.
        let storage = Storage::open(stor.clone(), db);
        assert!(
            storage
                .list_visible("", &byteburrow::storage::PathAccess::Storage)
                .await
                .expect("list")
                .iter()
                .all(|e| !e.path.starts_with(".byteburrow"))
        );

        let (s, _, text) = send(
            app.clone(),
            nc_request(
                "MOVE",
                &format!("{uploads}/.file"),
                Some(&auth),
                &[("destination", &dest)],
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{text}");
        let mut whole = Sha256::new();
        whole.update(&chunk1);
        whole.update(&chunk2);
        let video = row(db, stor.id, "Camera/VID_1.mp4")
            .await
            .expect("video row");
        assert_eq!(video.hash.as_deref(), Some(whole.finalize().as_slice()));
        assert_eq!(
            s3.object("nc/Camera/VID_1.mp4").map(|o| o.len()),
            Some(chunk1.len() + 4)
        );
        assert!(
            s3.keys().iter().all(|k| !k.contains(".byteburrow-upload")),
            "{:?}",
            s3.keys()
        );
        assert!(s3.no_open_uploads().await);
    });
}

#[test]
fn ftp_stor_writes_into_an_s3_storage_and_never_replaces() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let owner = make_user(db, "s3ftp", "pw").await;
        let stor = s3.make_storage(db, &owner, "ftp").await;
        Storage::open(stor.clone(), db)
            .mkdir(db, "scans")
            .await
            .expect("folder");
        let (user, pass) = make_drop(db, &owner, &stor, "scans").await;
        let addr = start(db).await;
        let mut ftp = login(addr, &user, &pass).await.expect("login");
        let pdf = b"%PDF-1.4 scanned";
        put(&mut ftp, "scan1.pdf", pdf).await.expect("STOR");
        ftp.mkdir("batch").await.expect("MKD");
        assert!(!s3.is_dir("ftp/scans/batch"), "no marker");
        assert!(
            row(db, stor.id, "scans/batch")
                .await
                .expect("row")
                .is_directory()
        );
        put(&mut ftp, "batch/p1.pdf", b"%PDF-1.4 p1")
            .await
            .expect("STOR p1");
        assert_eq!(s3.object("ftp/scans/scan1.pdf").as_deref(), Some(&pdf[..]));
        let names = ftp.nlst(None).await.expect("NLST");
        assert!(names.iter().any(|n| n.ends_with("scan1.pdf")), "{names:?}");
        assert!(
            put(&mut ftp, "scan1.pdf", b"other").await.is_err(),
            "no overwrite"
        );
        assert_eq!(s3.object("ftp/scans/scan1.pdf").as_deref(), Some(&pdf[..]));
        let stored = row(db, stor.id, "scans/scan1.pdf").await.expect("row");
        assert_eq!(stored.hash.as_deref(), Some(Sha256::digest(pdf).as_slice()));

        // The drop's folder removed: a STOR fails, as on disk, and never
        // recreates it.
        Storage::open(stor.clone(), db)
            .remove(db, "scans")
            .await
            .expect("remove folder");
        assert!(put(&mut ftp, "late.pdf", b"%PDF-1.4 late").await.is_err());
        assert!(row(db, stor.id, "scans").await.is_none());
        assert!(
            s3.keys().iter().all(|k| !k.starts_with("ftp/scans/")),
            "{:?}",
            s3.keys()
        );
        let _ = ftp.quit().await;
    });
}

#[test]
fn the_worker_content_endpoint_reads_s3_content() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let owner = make_user(db, "s3wk", "pw").await;
        let stor = s3.make_storage(db, &owner, "wk").await;
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0];
        bytes.extend_from_slice(uniq().as_bytes());
        Storage::open(stor, db)
            .put_bytes(db, "photo.jpg", &bytes)
            .await
            .expect("put");
        let queued = task::Entity::find()
            .filter(task::Column::Hash.eq(Sha256::digest(&bytes).to_vec()))
            .filter(task::Column::Kind.eq(queue::KIND_METADATA))
            .one(db)
            .await
            .expect("query")
            .expect("metadata task");
        let (worker, token) = byteburrow::auth::worker::create(db, format!("s3w-{}", uniq()), None)
            .await
            .expect("worker");
        let mut claimed = queue::claim(db, &[queue::KIND_METADATA], Some(&[queued.id]), 1)
            .await
            .expect("claim");
        let mut am: task::ActiveModel = claimed.remove(0).into();
        am.worker_id = Set(Some(worker.id));
        let task = am.update(db).await.expect("lease");
        let auth = format!("Bearer {}", token.expose_secret());
        let uri = format!("/api/worker/tasks/{}/content", task.id);
        let (s, h, _) = send(
            full_app(db),
            req(Method::GET, &uri, &auth, &[], Body::empty()),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h[header::CONTENT_LENGTH], bytes.len().to_string());
        let range = [(header::RANGE, "bytes=0-3")];
        let (s, _, _) = send(
            full_app(db),
            req(Method::GET, &uri, &auth, &range, Body::empty()),
        )
        .await;
        assert_eq!(s, StatusCode::PARTIAL_CONTENT);
    });
}

/// A chunked upload to an S3 storage is capped by `MAX_UPLOAD_BYTES` only
/// (#131 lifted the 5 GiB object cap): an `OC-Total-Length` beyond it is
/// refused (413) with the first chunk, before any byte is stored, and one
/// over 5 GiB within it is taken. A limit over S3's own 5 TiB per object
/// is capped there, also before any byte is stored.
#[test]
fn a_chunked_upload_to_s3_is_capped_by_max_upload_bytes_only() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let user = make_user(db, "s3big", "pw").await;
        let stor = s3.make_storage(db, &user, "big").await;
        let auth = app_password_basic(db, &user).await;
        let app_with = |max: u64| {
            let mut state = std::sync::Arc::try_unwrap(make_state(db.clone()))
                .ok()
                .expect("sole owner");
            state.config.max_upload_bytes = max;
            byteburrow::web::routes().with_state(std::sync::Arc::new(state))
        };
        let app = app_with(8 << 30);
        let uploads = format!("/remote.php/dav/uploads/{}/big1", user.username);
        let dest = format!(
            "http://localhost:3000/remote.php/dav/files/{}/{}/huge.mp4",
            user.username, stor.name
        );
        let mk = nc_request(
            "MKCOL",
            &uploads,
            Some(&auth),
            &[("destination", &dest)],
            Body::empty(),
        );
        assert_eq!(send(app.clone(), mk).await.0, StatusCode::CREATED);
        let over_s3 = app_with(6 << 40);
        for (app, total, want) in [
            (&app, (8u64 << 30) + 1, StatusCode::PAYLOAD_TOO_LARGE),
            (&over_s3, (5u64 << 40) + 1, StatusCode::PAYLOAD_TOO_LARGE),
            (&app, (5u64 << 30) + 1, StatusCode::CREATED),
        ] {
            let total = total.to_string();
            let put = nc_request(
                "PUT",
                &format!("{uploads}/1"),
                Some(&auth),
                &[("destination", &dest), ("oc-total-length", &total)],
                Body::from("x"),
            );
            let (s, _, text) = send(app.clone(), put).await;
            assert_eq!(s, want, "{total}: {text}");
        }
    });
}
