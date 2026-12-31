//! #118 over the full router: worker tokens reach `/api/worker/…` only and
//! nothing else accepts them; `/api/worker/…` accepts nothing else; admins
//! manage the tokens (shown once); a worker reaches only the tasks leased to
//! it, and its result is validated, stored and completes the task.

use crate::common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{photo, task, user};
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use byteburrow::web;
use common::image::jpeg_with_exif;
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};

async fn call(
    db: &DatabaseConnection,
    method: Method,
    uri: &str,
    headers: &[(header::HeaderName, &str)],
    body: Option<String>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut req = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        req = req.header(name, *value);
    }
    let body = body.map_or_else(Body::empty, Body::from);
    let app = web::routes().with_state(make_state(db.clone()));
    send(app, req.body(body).expect("request")).await
}

fn auth(value: &str) -> (header::HeaderName, &str) {
    (header::AUTHORIZATION, value)
}

const JSON: (header::HeaderName, &str) = (header::CONTENT_TYPE, "application/json");

/// A fresh worker; returns it and its `Bearer …` header value.
async fn worker(db: &DatabaseConnection, tag: &str) -> (byteburrow::entity::worker::Model, String) {
    let (row, token) = byteburrow::auth::worker::create(db, format!("{tag}-{}", uniq()), None)
        .await
        .expect("create worker");
    (row, format!("Bearer {}", token.expose_secret()))
}

async fn admin(db: &DatabaseConnection) -> user::Model {
    let mut am: user::ActiveModel = make_user(db, "wadmin", "pw").await.into();
    am.admin = Set(true);
    am.update(db).await.expect("make admin")
}

/// Write a unique JPEG and lease its `metadata` task to `worker_id`.
async fn leased_image(
    db: &DatabaseConnection,
    worker_id: uuid::Uuid,
) -> (task::Model, Vec<u8>, std::path::PathBuf) {
    let owner = make_user(db, "wowner", "pw").await;
    let (stor, root) = make_storage(db, &owner).await;
    let mut bytes = jpeg_with_exif();
    bytes.extend_from_slice(uniq().as_bytes());
    let hash = Sha256::digest(&bytes).to_vec();
    Storage::new(stor)
        .put_bytes(db, "holiday.jpg", &bytes)
        .await
        .expect("put photo");
    let queued = task::Entity::find()
        .filter(task::Column::Hash.eq(hash))
        .filter(task::Column::Kind.eq(queue::KIND_METADATA))
        .one(db)
        .await
        .expect("query task")
        .expect("metadata task queued");
    let mut claimed = queue::claim(db, &[queue::KIND_METADATA], Some(&[queued.id]), 1)
        .await
        .expect("claim");
    let mut am: task::ActiveModel = claimed.remove(0).into();
    am.worker_id = Set(Some(worker_id));
    (am.update(db).await.expect("lease to worker"), bytes, root)
}

#[test]
fn worker_tokens_reach_only_the_worker_api_and_it_takes_nothing_else() {
    runtime().block_on(async {
        let db = test_db().await;
        let (_, worker_auth) = worker(db, "scope").await;
        for uri in [
            "/api/user/me",
            "/api/storage",
            "/api/admin/workers",
            "/api/shares",
        ] {
            let (status, _, body) = call(db, Method::GET, uri, &[auth(&worker_auth)], None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}: {body}");
        }

        let user = make_user(db, "wscope", "pw").await;
        let session = bearer(db, &user).await;
        let cookie = session_cookie(db, &user).await;
        let app_password = app_password_basic(db, &user).await;
        let basic = basic(&user.username, "pw");
        let uri = format!("/api/worker/tasks/{}/content", uuid::Uuid::now_v7());
        for headers in [
            vec![auth(&session)],
            vec![auth(&app_password)],
            vec![auth(&basic)],
            vec![(header::COOKIE, cookie.as_str())],
            vec![(header::HeaderName::from_static("x-share-token"), "tok")],
            vec![],
        ] {
            let (status, _, body) = call(db, Method::GET, &uri, &headers, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{headers:?}: {body}");
        }
        let (status, _, _) = call(db, Method::GET, "/api/worker/ws", &[auth(&session)], None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "the WS upgrade too");
    });
}

#[test]
fn admins_manage_workers_and_the_token_is_shown_once() {
    runtime().block_on(async {
        let db = test_db().await;
        let admin = admin(db).await;
        let session = bearer(db, &admin).await;
        let name = format!("gpu-box-{}", uniq());
        let create = Some(serde_json::json!({ "name": name }).to_string());

        let (status, _, body) = call(
            db,
            Method::POST,
            "/api/admin/workers",
            &[auth(&session), JSON],
            create.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let created: serde_json::Value = serde_json::from_str(&body).expect("json");
        let token = created["token"].as_str().expect("token").to_string();
        assert!(token.starts_with("bbwrk_"), "{token}");
        let id = created["id"].as_str().expect("id").to_string();

        let (status, _, body) = call(
            db,
            Method::POST,
            "/api/admin/workers",
            &[auth(&session), JSON],
            create.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");

        // The suite DB keeps workers of earlier runs: page until found.
        let mut listed = None;
        for page in 1.. {
            let uri = format!("/api/admin/workers?per_page=200&page={page}");
            let (status, _, body) = call(db, Method::GET, &uri, &[auth(&session)], None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(!body.contains(&token), "the list never carries the token");
            let list: serde_json::Value = serde_json::from_str(&body).expect("json");
            let items = list["items"].as_array().expect("items").clone();
            listed = items.into_iter().find(|w| w["id"] == id.as_str());
            if listed.is_some() || page >= list["total_pages"].as_u64().expect("pages") {
                break;
            }
        }
        let listed = listed.expect("created worker listed");
        assert_eq!(listed["connected"], false);
        assert!(listed.get("token").is_none());
        assert_eq!(listed["created_by"], admin.id.to_string().as_str());

        // Not an admin, or an admin's app password: 403.
        let other = make_user(db, "wplain", "pw").await;
        let plain = bearer(db, &other).await;
        let admin_app_password = app_password_basic(db, &admin).await;
        for who in [&plain, &admin_app_password] {
            let (status, _, _) =
                call(db, Method::GET, "/api/admin/workers", &[auth(who)], None).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            let (status, _, _) = call(
                db,
                Method::POST,
                "/api/admin/workers",
                &[auth(who), JSON],
                create.clone(),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }

        // Revoke: the token stops working at once.
        let content = format!("/api/worker/tasks/{}/content", uuid::Uuid::now_v7());
        let worker_auth = format!("Bearer {token}");
        let (status, _, _) = call(db, Method::GET, &content, &[auth(&worker_auth)], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "valid token, unknown task");
        let uri = format!("/api/admin/workers/{id}");
        let (status, _, _) = call(db, Method::DELETE, &uri, &[auth(&session)], None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = call(db, Method::DELETE, &uri, &[auth(&session)], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = call(db, Method::GET, &content, &[auth(&worker_auth)], None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "revoked");
    });
}

#[test]
fn a_worker_reaches_only_tasks_leased_to_it() {
    runtime().block_on(async {
        let db = test_db().await;
        let (a, a_auth) = worker(db, "lease-a").await;
        let (_, b_auth) = worker(db, "lease-b").await;
        let (task, bytes, root) = leased_image(db, a.id).await;
        let content = format!("/api/worker/tasks/{}/content", task.id);
        let result = format!("/api/worker/tasks/{}/result", task.id);

        let (status, _, _) = call(db, Method::GET, &content, &[auth(&b_auth)], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "another worker's task");
        let (status, headers, _) = call(db, Method::GET, &content, &[auth(&a_auth)], None).await;
        assert_eq!(status, StatusCode::OK);
        let length = headers[header::CONTENT_LENGTH].to_str().expect("length");
        assert_eq!(length, bytes.len().to_string(), "the whole file");
        let range = (header::RANGE, "bytes=0-3");
        let (status, headers, _) =
            call(db, Method::GET, &content, &[auth(&a_auth), range], None).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(headers[header::CONTENT_LENGTH], "4");
        assert!(headers.contains_key(header::CONTENT_RANGE));

        let good = serde_json::json!({
            "v": 2, "kind": "metadata", "latitude": 50.5, "longitude": 14.25,
            "date_unix": 1_623_758_400, "custom": { "exif": { "make": "Worker" } }
        })
        .to_string();
        let (status, _, _) = call(
            db,
            Method::POST,
            &result,
            &[auth(&b_auth), JSON],
            Some(good.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "another worker's result");
        let (status, _, _) = call(
            db,
            Method::POST,
            &result,
            &[auth(&a_auth)],
            Some(good.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "JSON only");
        let bogus =
            serde_json::json!({ "v": 2, "kind": "metadata", "latitude": 100.0 }).to_string();
        let (status, _, _) = call(
            db,
            Method::POST,
            &result,
            &[auth(&a_auth), JSON],
            Some(bogus),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "validated");

        let (status, _, body) = call(
            db,
            Method::POST,
            &result,
            &[auth(&a_auth), JSON],
            Some(good.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let stored = photo::Entity::find_by_id(task.hash.clone())
            .one(db)
            .await
            .expect("query photo")
            .expect("photo stored from the worker result");
        assert_eq!(stored.latitude, Some(50.5));
        let done = task::Entity::find_by_id(task.id)
            .one(db)
            .await
            .expect("query task")
            .expect("task");
        assert_eq!(done.status, "done");
        let geocode = task::Entity::find()
            .filter(task::Column::Hash.eq(task.hash.clone()))
            .filter(task::Column::Kind.eq(queue::KIND_GEOCODE))
            .one(db)
            .await
            .expect("query geocode");
        assert!(geocode.is_some(), "coordinates queue geocoding in core");

        // Done: no longer leased, so neither endpoint reaches it.
        let (status, _, _) = call(
            db,
            Method::POST,
            &result,
            &[auth(&a_auth), JSON],
            Some(good),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = call(db, Method::GET, &content, &[auth(&a_auth)], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        std::fs::remove_dir_all(root).ok();
    });
}

/// Content changed outside ByteBurrow after the assignment (re-hash
/// pending): a transient 409 the worker retries, not a 404 that would drop
/// the task.
#[test]
fn stale_content_is_a_retryable_conflict() {
    runtime().block_on(async {
        let db = test_db().await;
        let (w, w_auth) = worker(db, "stale").await;
        let (task, bytes, root) = leased_image(db, w.id).await;
        let mut changed = bytes.clone();
        changed.extend_from_slice(b"edited outside");
        std::fs::write(root.join("holiday.jpg"), &changed).expect("edit outside");
        let content = format!("/api/worker/tasks/{}/content", task.id);
        let (status, _, body) = call(db, Method::GET, &content, &[auth(&w_auth)], None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let still = task::Entity::find_by_id(task.id)
            .one(db)
            .await
            .expect("query task")
            .expect("task");
        assert_eq!(still.status, "leased", "the lease is kept for the retry");
        std::fs::remove_dir_all(root).ok();
    });
}

/// Re-arm the `metadata` task of `hash` (as the hash endpoint's `force` does).
async fn rearm(db: &DatabaseConnection, hash: &[u8]) {
    queue::enqueue(
        db,
        hash,
        queue::KIND_METADATA,
        serde_json::json!({}),
        "",
        queue::OnExisting::Rearm,
    )
    .await
    .expect("re-arm");
}

async fn status_of(db: &DatabaseConnection, id: uuid::Uuid) -> task::Model {
    task::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("query task")
        .expect("task")
}

/// A re-arm while a worker holds the task (attempts → 0, still leased) is
/// not lost when the worker's result arrives: the task is `pending` again,
/// not `done` — the result was for the old input.
#[test]
fn a_result_for_a_task_re_armed_while_leased_leaves_it_pending() {
    runtime().block_on(async {
        let db = test_db().await;
        let (w, w_auth) = worker(db, "rearm-result").await;
        let (task, _, root) = leased_image(db, w.id).await;
        rearm(db, &task.hash).await;
        let leased = status_of(db, task.id).await;
        assert_eq!((leased.status.as_str(), leased.attempts), ("leased", 0));

        let result = format!("/api/worker/tasks/{}/result", task.id);
        let body = serde_json::json!({ "v": 2, "kind": "metadata" }).to_string();
        let (status, _, body) = call(
            db,
            Method::POST,
            &result,
            &[auth(&w_auth), JSON],
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let after = status_of(db, task.id).await;
        assert_eq!(after.status, "pending", "the re-arm survives");
        assert!(after.next_attempt_at <= chrono::Utc::now(), "due at once");
        std::fs::remove_dir_all(root).ok();
    });
}

/// The same for a non-retryable failure the worker reports (the control
/// channel's path: re-read with `leased_to`, then `fail`): `pending` at
/// once, not `failed`.
#[test]
fn a_failure_for_a_task_re_armed_while_leased_leaves_it_pending() {
    runtime().block_on(async {
        let db = test_db().await;
        let (w, _) = worker(db, "rearm-fail").await;
        let (task, _, root) = leased_image(db, w.id).await;
        rearm(db, &task.hash).await;
        let held = queue::leased_to(db, task.id, w.id)
            .await
            .expect("query lease")
            .expect("still leased to the worker");
        queue::fail(db, &held, "bad input", false)
            .await
            .expect("fail");
        let after = status_of(db, task.id).await;
        assert_eq!(after.status, "pending", "the re-arm survives");
        assert!(after.next_attempt_at <= chrono::Utc::now(), "due at once");
        std::fs::remove_dir_all(root).ok();
    });
}
