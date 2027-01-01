//! #119: thumbnails are rendered by the processing worker only — queued for
//! the common image types, never run by core — posted back as one
//! multipart result that core validates before writing anything, served
//! publicly at `/thumbnail/{hash}/{size}`, flagged in the listings and
//! garbage-collected with the content. The type icons are served at
//! `/icons/{category}.svg`. STL meshes (#124) are rendered by the worker too.

use crate::common;
use crate::worker_ws_integration::{eventually, new_worker, server};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{task, thumbnail};
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use byteburrow::storage::thumbnail::{SIZES, get_thumbnail_path};
use byteburrow::web;
use byteburrow_worker::api::{MAX_THUMBNAIL_BYTES, multipart_content_type, thumbnail_multipart};
use common::image::{bmp, jpeg_with_exif};
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const WEBP: &[u8] = b"RIFF\x04\0\0\0WEBPVP8 fake";

async fn task_of(db: &DatabaseConnection, hash: &[u8], kind: &str) -> Option<task::Model> {
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(kind))
        .one(db)
        .await
        .expect("query task")
}

async fn put(db: &DatabaseConnection, storage: &Storage, path: &str, bytes: &[u8]) -> Vec<u8> {
    storage.put_bytes(db, path, bytes).await.expect("put");
    Sha256::digest(bytes).to_vec()
}

/// A unique decodable image (at least 32 pixels, so the whole salt fits).
fn unique_bmp(w: u32, h: u32) -> Vec<u8> {
    assert!(w * h >= 32);
    bmp(w, h, &Sha256::digest(uniq().as_bytes()))
}

async fn call(
    db: &DatabaseConnection,
    method: Method,
    uri: &str,
    headers: &[(header::HeaderName, String)],
    body: Vec<u8>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut req = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        req = req.header(name, value);
    }
    let app = web::routes().with_state(make_state(db.clone()));
    send(app, req.body(Body::from(body)).expect("request")).await
}

async fn get(db: &DatabaseConnection, uri: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    call(db, Method::GET, uri, &[], Vec::new()).await
}

fn files(hash: &[u8]) -> Vec<PathBuf> {
    let dir = PathBuf::from(thumbnail_dir());
    SIZES
        .iter()
        .map(|size| get_thumbnail_path(&dir, &hex::encode(hash), size))
        .collect()
}

async fn has_row(db: &DatabaseConnection, hash: &[u8]) -> bool {
    thumbnail::Entity::find_by_id(hash.to_vec())
        .one(db)
        .await
        .expect("query thumbnail")
        .is_some()
}

#[test]
fn thumbnails_are_queued_for_common_images_only_and_core_never_runs_them() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "thq", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor);
        let salt = uniq();
        let jpeg = put(
            db,
            &storage,
            "a.jpg",
            &[jpeg_with_exif(), salt.clone().into()].concat(),
        )
        .await;
        let image = put(db, &storage, "b.bmp", &unique_bmp(8, 8)).await;
        for (path, bytes) in [("c.txt", "text"), ("d.heic", "heic"), ("e.mp4", "video")] {
            let hash = put(db, &storage, path, format!("{bytes}{salt}").as_bytes()).await;
            assert!(
                task_of(db, &hash, queue::KIND_METADATA).await.is_some(),
                "{path}"
            );
            assert!(
                task_of(db, &hash, queue::KIND_THUMBNAILS).await.is_none(),
                "{path} gets an icon, no thumbnail task"
            );
        }
        assert!(task_of(db, &jpeg, queue::KIND_THUMBNAILS).await.is_some());

        // No worker is connected: core's runner still leaves it alone.
        let pending = task_of(db, &image, queue::KIND_THUMBNAILS)
            .await
            .expect("thumbnails task queued");
        let ran = byteburrow::job::run_tasks_until_settled(db, &[pending.id])
            .await
            .expect("run");
        assert_eq!(ran, 0);
        let after = task_of(db, &image, queue::KIND_THUMBNAILS).await.unwrap();
        assert_eq!((after.status.as_str(), after.attempts), ("pending", 0));
        assert!(!queue::claimable_core_kinds(&[]).contains(&queue::KIND_THUMBNAILS));
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn the_public_route_needs_no_login_and_checks_its_input_first() {
    runtime().block_on(async {
        let db = test_db().await;
        let hash = Sha256::digest(uniq().as_bytes()).to_vec();
        let hex = hex::encode(&hash);
        let small = &files(&hash)[1];
        std::fs::create_dir_all(small.parent().unwrap()).unwrap();
        std::fs::write(small, WEBP).unwrap();

        let (status, headers, body) = get(db, &format!("/thumbnail/{hex}/small")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers[header::CONTENT_TYPE], "image/webp");
        assert_eq!(
            headers[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert_eq!(body.as_bytes(), WEBP);
        assert_eq!(
            get(db, &format!("/thumbnail/{hex}/mini")).await.0,
            StatusCode::NOT_FOUND
        );

        for bad in [
            format!("/thumbnail/{}/small", hex.to_uppercase()),
            format!("/thumbnail/{}/small", &hex[1..]),
            format!("/thumbnail/{hex}0/small"),
            format!("/thumbnail/{hex}/huge"),
            format!("/thumbnail/{hex}/small/extra"),
            format!("/thumbnail/{hex}"),
            format!("/thumbnail/{hex}/..%2Fsmall"),
            "/thumbnail/..%2F..%2Fetc%2Fpasswd/small".to_string(),
            "/thumbnail/../../etc/passwd/small".to_string(),
            "/thumbnail".to_string(),
            "/thumbnail/".to_string(),
        ] {
            assert_eq!(get(db, &bad).await.0, StatusCode::BAD_REQUEST, "{bad}");
        }
        std::fs::remove_file(small).unwrap();
    });
}

#[test]
fn icons_are_served_as_svg_and_nothing_else_is() {
    runtime().block_on(async {
        let db = test_db().await;
        for icon in web::icons::CATEGORIES {
            let (status, headers, body) = get(db, &format!("/icons/{icon}.svg")).await;
            assert_eq!(status, StatusCode::OK, "{icon}");
            assert_eq!(headers[header::CONTENT_TYPE], "image/svg+xml");
            assert!(body.contains("currentColor"), "{icon}");
        }
        for missing in ["/icons/nope.svg", "/icons/LICENSE", "/icons/image"] {
            assert_eq!(get(db, missing).await.0, StatusCode::NOT_FOUND, "{missing}");
        }
    });
}

/// A thumbnails task of a fresh image, leased to a fresh worker; returns
/// the task, the worker's `Bearer` header and the storage.
async fn leased(db: &DatabaseConnection) -> (task::Model, String, Storage, PathBuf) {
    let owner = make_user(db, "thr", "pw").await;
    let (stor, root) = make_storage(db, &owner).await;
    let storage = Storage::new(stor);
    let hash = put(db, &storage, "e.bmp", &unique_bmp(8, 8)).await;
    let (w, token) = new_worker(db, &format!("thumbs-{}", uniq())).await;
    let queued = task_of(db, &hash, queue::KIND_THUMBNAILS).await.unwrap();
    let mut claimed = queue::claim(db, &[queue::KIND_THUMBNAILS], Some(&[queued.id]), 1)
        .await
        .expect("claim");
    let mut am: task::ActiveModel = claimed.remove(0).into();
    am.worker_id = Set(Some(w.id));
    let task = am.update(db).await.expect("lease to worker");
    (task, format!("Bearer {token}"), storage, root)
}

async fn post(
    db: &DatabaseConnection,
    task: &task::Model,
    bearer: &str,
    parts: &[(&str, &[u8])],
) -> StatusCode {
    let headers = [
        (header::AUTHORIZATION, bearer.to_string()),
        (header::CONTENT_TYPE, multipart_content_type("tEsT")),
    ];
    let uri = format!("/api/worker/tasks/{}/result", task.id);
    let body = thumbnail_multipart("tEsT", parts);
    call(db, Method::POST, &uri, &headers, body).await.0
}

#[test]
fn a_result_is_validated_before_anything_is_written_and_gc_removes_it() {
    runtime().block_on(async {
        let db = test_db().await;
        let (task, bearer, storage, root) = leased(db).await;
        let nothing_written = || async {
            assert!(files(&task.hash).iter().all(|f| !f.exists()));
            assert!(!has_row(db, &task.hash).await);
            let t = task_of(db, &task.hash, queue::KIND_THUMBNAILS)
                .await
                .unwrap();
            assert_eq!(t.status, "leased", "the task is still the worker's");
        };
        let mut big = WEBP.to_vec();
        big.resize(MAX_THUMBNAIL_BYTES + 1, 0);
        let png: &[u8] = b"\x89PNG\r\n\x1a\n0000";
        for (parts, want) in [
            (
                vec![("mini", WEBP), ("small", WEBP)],
                StatusCode::BAD_REQUEST,
            ),
            (
                vec![("mini", WEBP), ("small", WEBP), ("large", png)],
                StatusCode::BAD_REQUEST,
            ),
            (
                vec![
                    ("mini", WEBP),
                    ("small", WEBP),
                    ("large", WEBP),
                    ("huge", WEBP),
                ],
                StatusCode::BAD_REQUEST,
            ),
            (
                vec![("mini", WEBP), ("small", WEBP), ("large", &big)],
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
        ] {
            assert_eq!(
                post(db, &task, &bearer, &parts).await,
                want,
                "{:?}",
                parts.len()
            );
            nothing_written().await;
        }
        // A JSON (metadata) result does not fit a thumbnails task.
        let headers = [
            (header::AUTHORIZATION, bearer.clone()),
            (header::CONTENT_TYPE, "application/json".to_string()),
        ];
        let uri = format!("/api/worker/tasks/{}/result", task.id);
        let json = br#"{"v":3,"kind":"metadata"}"#.to_vec();
        let (status, _, _) = call(db, Method::POST, &uri, &headers, json).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        nothing_written().await;

        let all = [("mini", WEBP), ("small", WEBP), ("large", WEBP)];
        let (_, other) = new_worker(db, &format!("thumbs-other-{}", uniq())).await;
        assert_eq!(
            post(db, &task, &format!("Bearer {other}"), &all).await,
            StatusCode::NOT_FOUND,
            "another worker's task"
        );
        nothing_written().await;

        assert_eq!(post(db, &task, &bearer, &all).await, StatusCode::OK);
        assert!(
            files(&task.hash)
                .iter()
                .all(|f| std::fs::read(f).unwrap() == WEBP)
        );
        assert!(has_row(db, &task.hash).await);
        let done = task_of(db, &task.hash, queue::KIND_THUMBNAILS)
            .await
            .unwrap();
        assert_eq!(done.status, "done");
        assert_eq!(
            post(db, &task, &bearer, &all).await,
            StatusCode::NOT_FOUND,
            "a finished task takes no second result"
        );

        // The last reference goes: the row in the GC transaction, the
        // files after it.
        storage.remove(db, "e.bmp").await.expect("remove");
        assert!(!has_row(db, &task.hash).await);
        assert!(files(&task.hash).iter().all(|f| !f.exists()));
        std::fs::remove_dir_all(root).ok();
    });
}

fn entry<'a>(listing: &'a serde_json::Value, path: &str) -> &'a serde_json::Value {
    listing["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|e| e["path"] == path)
        .unwrap_or_else(|| panic!("{path} in {listing}"))
}

#[test]
fn a_real_worker_renders_thumbnails_that_the_listings_then_show() {
    runtime().block_on(async {
        let (_scratch, db, addr, _state) = server().await;
        let owner = make_user(&db, "thrt", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage_id = stor.id;
        let storage = Storage::new(stor);
        let hash = put(&db, &storage, "pics/photo.bmp", &unique_bmp(300, 200)).await;
        put(&db, &storage, "pics/notes.txt", uniq().as_bytes()).await;
        // Image bytes decide whatever the name; a JPEG signature over
        // garbage is queued and the worker completes it unrendered.
        let misnamed = put(&db, &storage, "pics/scan.dat", &unique_bmp(8, 8)).await;
        let corrupt = [&b"\xFF\xD8\xFF"[..], uniq().as_bytes()].concat();
        let fake = put(&db, &storage, "pics/corrupt.jpg", &corrupt).await;
        // One content under a RAW name (older entry) and a TIFF name: the
        // assignment picks the TIFF entry, so it is rendered.
        let twin_bytes = common::image::tiff(8, 8, &Sha256::digest(uniq().as_bytes()));
        let twin = put(&db, &storage, "pics/twin.nef", &twin_bytes).await;
        assert!(task_of(&db, &twin, queue::KIND_THUMBNAILS).await.is_none());
        storage
            .copy(&db, "pics/twin.nef", "pics/twin.tif", false)
            .await
            .expect("copy");
        // Camera RAW starts with a TIFF header the RAW name refines: not
        // queued under a RAW name; queued as a TIFF under a neutral one,
        // then renamed to RAW (retyped), the assignment drops its task
        // (#124: a later thumbnail backfill queues it if a worker ever
        // renders the type).
        let tiff_head = |salt: String| [&b"II*\0\x08\0\0\0"[..], salt.as_bytes()].concat();
        let raw = put(&db, &storage, "pics/raw.dng", &tiff_head(uniq())).await;
        assert!(task_of(&db, &raw, queue::KIND_THUMBNAILS).await.is_none());
        let renamed = put(&db, &storage, "pics/raw.dat", &tiff_head(uniq())).await;
        assert!(
            task_of(&db, &renamed, queue::KIND_THUMBNAILS)
                .await
                .is_some()
        );
        storage
            .rename(&db, "pics/raw.dat", "pics/raw.cr2", false)
            .await
            .expect("rename");
        let auth = [(header::AUTHORIZATION, bearer(&db, &owner).await)];
        let list_uri = format!("/api/storage/{storage_id}/entries?path=pics");
        let list = || async {
            let (status, _, body) = call(&db, Method::GET, &list_uri, &auth, Vec::new()).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            serde_json::from_str::<serde_json::Value>(&body).expect("json")
        };
        let before = list().await;
        assert_eq!(entry(&before, "pics/photo.bmp")["has_thumbnail"], false);
        assert_eq!(
            entry(&before, "pics/photo.bmp")["content_type"],
            "image/bmp"
        );

        let (_, token) = new_worker(&db, "thumb-round-trip").await;
        let config = byteburrow_worker::config::WorkerConfig::from_vars([
            (
                "BYTEBURROW_WORKER__CORE_URL".to_string(),
                format!("http://{addr}"),
            ),
            ("BYTEBURROW_WORKER__TOKEN".to_string(), token),
        ])
        .expect("worker config");
        let client = tokio::spawn(byteburrow_worker::client::run(
            config,
            byteburrow_worker::ops::all(Default::default(), None, None),
        ));
        eventually("the worker to render the thumbnails", || async {
            let mut done = true;
            for h in [&hash, &misnamed, &fake, &twin] {
                done &= task_of(&db, h, queue::KIND_THUMBNAILS)
                    .await
                    .is_some_and(|t| t.status == "done");
            }
            done && task_of(&db, &renamed, queue::KIND_THUMBNAILS)
                .await
                .is_none()
        })
        .await;
        client.abort();
        assert!(has_row(&db, &misnamed).await, "image bytes are rendered");
        assert!(
            !has_row(&db, &fake).await,
            "undecodable, settles unrendered"
        );
        assert!(has_row(&db, &twin).await, "rendered via its TIFF entry");
        assert!(
            !has_row(&db, &renamed).await,
            "retyped as RAW, its task is dropped unrendered"
        );

        for file in files(&hash) {
            let data = std::fs::read(&file).expect("stored thumbnail");
            assert!(byteburrow_worker::api::is_webp(&data), "{file:?}");
        }
        let after = list().await;
        assert_eq!(entry(&after, "pics/photo.bmp")["has_thumbnail"], true);
        let notes = entry(&after, "pics/notes.txt");
        assert_eq!(
            (
                notes["has_thumbnail"].clone(),
                notes["content_type"].clone()
            ),
            (false.into(), "text/plain".into())
        );

        let hex = hex::encode(&hash);
        let (status, headers, _) = get(&db, &format!("/thumbnail/{hex}/large")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "image/webp");

        let cookie = [(header::COOKIE, session_cookie(&db, &owner).await)];
        let index = format!("/api/storage/{storage_id}/index/pics/");
        let (status, _, html) = call(&db, Method::GET, &index, &cookie, Vec::new()).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains(&format!("/thumbnail/{hex}/mini")), "{html}");
        assert!(html.contains("/icons/text.svg"), "{html}");

        storage.remove(&db, "pics/photo.bmp").await.expect("remove");
        assert!(files(&hash).iter().all(|f| !Path::new(f).exists()));
        storage.remove(&db, "pics/scan.dat").await.expect("remove");
        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}

#[test]
fn with_me_tells_a_single_file_recipient_the_hash_and_thumbnail() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "thsh", "pw").await;
        let recipient = make_user(db, "thsr", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());
        let hash = put(db, &storage, "photo.bmp", &unique_bmp(8, 8)).await;
        let file = byteburrow::entity::entry::Entity::find()
            .filter(byteburrow::entity::entry::Column::StorageId.eq(stor.id))
            .filter(byteburrow::entity::entry::Column::Path.eq("photo.bmp"))
            .one(db)
            .await
            .expect("query entry")
            .expect("entry row");
        let share_id = byteburrow::entity::shared::ActiveModel {
            path_id: Set(file.id),
            owner_id: Set(stor.default_user),
            token: Set(None),
            can_write: Set(false),
            user_ids: Set(vec![recipient.id]),
            group_ids: Set(vec![]),
            expires_at: Set(None),
            created_at: Set(chrono::Utc::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert share")
        .id;
        let auth = [(header::AUTHORIZATION, bearer(db, &recipient).await)];
        let with_me = || async {
            let (status, _, body) =
                call(db, Method::GET, "/api/shares/with-me", &auth, Vec::new()).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let shares: serde_json::Value = serde_json::from_str(&body).expect("json");
            shares
                .as_array()
                .expect("array")
                .iter()
                .find(|s| s["id"] == share_id.to_string())
                .expect("share listed")
                .clone()
        };
        let before = with_me().await;
        assert_eq!(before["hash"], serde_json::json!(hash));
        assert_eq!(before["has_thumbnail"], false);

        thumbnail::ActiveModel {
            hash: Set(hash.clone()),
            created_at: Set(chrono::Utc::now()),
        }
        .insert(db)
        .await
        .expect("insert thumbnail row");
        assert_eq!(with_me().await["has_thumbnail"], true);
        thumbnail::Entity::delete_by_id(hash)
            .exec(db)
            .await
            .expect("cleanup");
        std::fs::remove_dir_all(root).ok();
    });
}

/// A binary STL of the unit cube's 12 triangles under a unique header.
fn unique_binary_cube() -> Vec<u8> {
    let mut out = uniq().into_bytes();
    out.resize(80, b' ');
    out.extend_from_slice(&12u32.to_le_bytes());
    let v = |i: u8| [f32::from(i & 1), f32::from((i >> 1) & 1), f32::from(i >> 2)];
    // Corners by bits (x, y, z); two triangles per face.
    let faces = [
        [0, 1, 3, 2],
        [4, 5, 7, 6],
        [0, 1, 5, 4],
        [2, 3, 7, 6],
        [0, 2, 6, 4],
        [1, 3, 7, 5],
    ];
    for [a, b, c, d] in faces {
        for tri in [[a, b, c], [a, c, d]] {
            out.extend_from_slice(&[0; 12]);
            for corner in tri {
                for value in v(corner) {
                    out.extend_from_slice(&value.to_le_bytes());
                }
            }
            out.extend_from_slice(&[0; 2]);
        }
    }
    out
}

#[test]
fn a_worker_renders_the_thumbnails_of_an_uploaded_stl() {
    runtime().block_on(async {
        let (_scratch, db, addr, _state) = server().await;
        let owner = make_user(&db, "thstl", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        let storage = Storage::new(stor);
        let (row, token) = new_worker(&db, "stl-renderer").await;
        let config = byteburrow_worker::config::WorkerConfig::from_vars([
            (
                "BYTEBURROW_WORKER__CORE_URL".to_string(),
                format!("http://{addr}"),
            ),
            ("BYTEBURROW_WORKER__TOKEN".to_string(), token),
        ])
        .expect("worker config");
        let client = tokio::spawn(byteburrow_worker::client::run(
            config,
            byteburrow_worker::ops::all(Default::default(), None, None),
        ));
        // The worker announces STL; from then on a write queues it.
        eventually("the worker to announce STL", || async {
            byteburrow::entity::worker::Entity::find_by_id(row.id)
                .one(&db)
                .await
                .expect("query worker")
                .is_some_and(|w| w.thumbnail_types.iter().any(|t| t == "model/stl"))
        })
        .await;
        let binary = put(&db, &storage, "models/cube.stl", &unique_binary_cube()).await;
        let ascii_cube = format!(
            "solid {}\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid\n",
            uniq()
        );
        let ascii = put(&db, &storage, "models/plate.stl", ascii_cube.as_bytes()).await;
        // An empty solid is typed STL but draws nothing.
        let empty = format!("solid {}\nendsolid\n", uniq());
        let empty = put(&db, &storage, "models/empty.stl", empty.as_bytes()).await;
        eventually("the worker to settle the STL tasks", || async {
            let mut done = true;
            for h in [&binary, &ascii, &empty] {
                done &= task_of(&db, h, queue::KIND_THUMBNAILS)
                    .await
                    .is_some_and(|t| t.status == "done");
            }
            done
        })
        .await;
        client.abort();
        for hash in [&binary, &ascii] {
            assert!(has_row(&db, hash).await, "rendered");
            for file in files(hash) {
                let data = std::fs::read(&file).expect("stored thumbnail");
                assert!(byteburrow_worker::api::is_webp(&data), "{file:?}");
            }
        }
        assert!(!has_row(&db, &empty).await, "nothing to draw, no thumbnail");
        for path in ["models/cube.stl", "models/plate.stl", "models/empty.stl"] {
            storage.remove(&db, path).await.expect("remove");
        }
        std::fs::remove_dir_all(root).ok();
        db.close().await.expect("close scratch db");
    });
}
