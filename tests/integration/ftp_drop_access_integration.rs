//! Who may use an FTP drop and how it is managed (#96, ADR 0018 decisions
//! 2 and 4): only drop credentials log in over FTP, a drop credential is
//! refused by every other door, failed logins are rate-limited, a revoked
//! drop or lost write access stops it, and the REST API is owner-scoped.

use crate::common::ftp::{MAX_FAILURES, code, login, make_drop, put, start, start_with};
use crate::common::{
    app_password_basic, basic, bearer, full_app, make_group, make_storage, make_user, runtime,
    send, share_dir, storage_for, test_db,
};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{ftp_drop, shared};
use byteburrow::ftp::credential::{self, LoginError};
use byteburrow::web::rate_limit::RateLimiter;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use std::net::IpAddr;
use std::time::Duration;

fn request(method: &str, uri: &str, auth: &str, body: Body) -> Request<Body> {
    Request::builder()
        .method(Method::from_bytes(method.as_bytes()).expect("method"))
        .uri(uri)
        .header(header::AUTHORIZATION, auth)
        .header(header::CONTENT_TYPE, "application/json")
        .header("depth", "1")
        .body(body)
        .expect("request")
}

#[test]
fn only_drop_credentials_log_in_and_a_drop_opens_no_other_door() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_doors", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let addr = start(db).await;

        login(addr, &user, &pass).await.expect("the drop logs in");
        let row = credential::find_by_name(db, &user)
            .await
            .expect("query")
            .expect("row");
        assert!(row.last_used_at.is_some(), "a login is recorded");
        assert_eq!(
            code(login(addr, &owner.username, "account-pass").await),
            530
        );
        let app = app_password_basic(db, &owner).await;
        let app_pass = String::from_utf8(
            base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                app.trim_start_matches("Basic "),
            )
            .expect("base64"),
        )
        .expect("utf8");
        let app_pass = app_pass.split_once(':').expect("user:pass").1.to_string();
        assert_eq!(code(login(addr, &owner.username, &app_pass).await), 530);
        assert_eq!(code(login(addr, &user, "wrong").await), 530);

        let doors = [
            ("GET", "/api/user/me".to_string()),
            ("PROPFIND", format!("/dav/storage/{}", stor.id)),
            ("PROPFIND", format!("/remote.php/dav/files/{user}")),
            (
                "GET",
                "/api/worker/tasks/00000000-0000-0000-0000-000000000000/content".into(),
            ),
        ];
        for (method, uri) in &doors {
            for auth in [
                basic(&user, &pass),
                basic(&owner.username, &pass),
                format!("Bearer {pass}"),
            ] {
                let (status, _, _) =
                    send(full_app(db), request(method, uri, &auth, Body::empty())).await;
                assert_eq!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "{method} {uri} with {auth:?}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn failed_logins_fill_the_ip_and_user_buckets() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_rl", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;

        // Over FTP: after the failures even the right password is refused.
        let addr = start(db).await;
        for _ in 0..MAX_FAILURES {
            assert_eq!(code(login(addr, &user, "wrong").await), 530);
        }
        assert_eq!(code(login(addr, &user, &pass).await), 530, "limited");

        // Per user: from another IP too. Per IP: for another drop too.
        let limiter: &'static RateLimiter =
            Box::leak(Box::new(RateLimiter::new(2, Duration::from_secs(60))));
        let ip = |s: &str| Some(s.parse::<IpAddr>().expect("ip"));
        let (other, other_pass) = make_drop(db, &owner, &stor, "").await;
        for _ in 0..2 {
            let refused = credential::login(db, limiter, &user, "wrong", ip("10.0.0.1")).await;
            assert!(matches!(refused, Err(LoginError::Invalid)));
        }
        let refused = credential::login(db, limiter, &user, &pass, ip("10.0.0.2")).await;
        assert!(
            matches!(refused, Err(LoginError::RateLimited)),
            "user bucket"
        );
        let refused = credential::login(db, limiter, &other, &other_pass, ip("10.0.0.1")).await;
        assert!(matches!(refused, Err(LoginError::RateLimited)), "IP bucket");
        credential::login(db, limiter, &other, &other_pass, ip("10.0.0.3"))
            .await
            .expect("another IP and drop are unaffected");
        // Drop names have their own bucket: an account of the same name
        // (Basic, DAV, web login use `user:<name>`) stays unaffected.
        assert!(limiter.is_limited(&format!("ftp:{user}")));
        assert!(!limiter.is_limited(&format!("user:{user}")));

        // Failed-login log lines name only existing drops, never raw input.
        assert_eq!(
            credential::loggable_name(db, &user.to_uppercase()).await,
            user
        );
        assert_eq!(credential::loggable_name(db, &pass).await, "<unknown>");
        assert_eq!(
            credential::loggable_name(db, "p@ss word").await,
            "<unknown>"
        );
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn a_revoked_drop_or_lost_write_access_stops_it() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_rev", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let limiter: &'static RateLimiter =
            Box::leak(Box::new(RateLimiter::new(100, Duration::from_secs(60))));
        let addr = start_with(db, limiter, u64::MAX).await;
        let mut ftp = login(addr, &user, &pass).await.expect("login");
        put(&mut ftp, "before.pdf", b"ok").await.expect("STOR");

        let id = credential::find_by_name(db, &user)
            .await
            .expect("q")
            .expect("row")
            .id;
        let auth = bearer(db, &owner).await;
        let uri = format!("/api/user/me/ftp-drops/{id}");
        let (status, _, _) =
            send(full_app(db), request("DELETE", &uri, &auth, Body::empty())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            code(put(&mut ftp, "after.pdf", b"no").await),
            550,
            "open session"
        );
        assert!(!root.join("after.pdf").exists());
        assert_eq!(code(login(addr, &user, &pass).await), 530, "new login");

        // A recipient of a writable share: stops when the share turns read-only.
        let recipient = make_user(db, "ftp_share", "account-pass").await;
        let group = make_group(db).await;
        let other_stor = storage_for(db, owner.id, group.id).await;
        std::fs::create_dir_all(std::path::Path::new(&other_stor.path).join("inbox"))
            .expect("mkdir");
        let share = share_dir(db, &other_stor, "inbox", &recipient, true).await;
        let (user, pass) = make_drop(db, &recipient, &other_stor, "inbox").await;
        let mut ftp = login(addr, &user, &pass)
            .await
            .expect("share recipient's drop");
        put(&mut ftp, "via-share.pdf", b"ok").await.expect("STOR");
        shared::ActiveModel {
            id: Set(share),
            can_write: Set(false),
            ..Default::default()
        }
        .update(db)
        .await
        .expect("make the share read-only");
        assert_eq!(code(put(&mut ftp, "late.pdf", b"no").await), 550);
        assert_eq!(code(login(addr, &user, &pass).await), 530);
        let refused = credential::create(db, recipient.id, other_stor.id, "inbox", "ftp-ro").await;
        assert!(refused.is_err(), "no drop without write access");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(&other_stor.path);
    });
}

#[test]
fn concurrent_creates_of_one_name_give_one_drop_and_a_conflict() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_race", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        // At most 32 characters, whatever the length of the process id.
        let name = format!("race-{}", uuid::Uuid::new_v4().simple())[..32].to_string();
        for _ in 0..5 {
            let (a, b) = tokio::join!(
                credential::create(db, owner.id, stor.id, "", &name),
                credential::create(db, owner.id, stor.id, "", &name)
            );
            let errors: Vec<_> = [a, b].into_iter().filter_map(Result::err).collect();
            assert!(
                errors
                    .iter()
                    .all(|e| matches!(e, byteburrow::web::ApiError::Conflict { .. })),
                "only conflicts: {errors:?}"
            );
            let rows = ftp_drop::Entity::find()
                .filter(ftp_drop::Column::Name.eq(name.as_str()))
                .all(db)
                .await
                .expect("query drops");
            assert_eq!(rows.len(), 1);
        }
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn the_rest_api_creates_lists_and_revokes_the_callers_drops() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_api", "account-pass").await;
        let stranger = make_user(db, "ftp_api_x", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::create_dir_all(root.join("scans")).expect("mkdir");
        let auth = bearer(db, &owner).await;
        let name = format!("api-{}", crate::common::uniq()).replace('_', "-");
        let create = |name: String, folder: &str| {
            serde_json::json!({ "name": name, "storage_id": stor.id, "folder": folder }).to_string()
        };
        let post = |auth: String, body: String| {
            request("POST", "/api/user/me/ftp-drops", &auth, Body::from(body))
        };

        let (status, _, body) = send(
            full_app(db),
            post(auth.clone(), create(name.to_uppercase(), "/scans/")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let created: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(created["name"], name.as_str(), "lowercased");
        assert_eq!(created["folder"], "scans");
        assert_eq!(created["storage_name"], stor.name.as_str());
        let password = created["password"].as_str().expect("password").to_string();
        assert_eq!(password.len(), credential::PASSWORD_LEN);
        login(start(db).await, &name, &password)
            .await
            .expect("FTP login");

        let (status, _, _) = send(
            full_app(db),
            post(auth.clone(), create(name.clone(), "scans")),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        for (bad_name, folder) in [
            ("bad name", "scans"),
            ("ok-name-x", "missing"),
            ("ok-name-y", "../x"),
        ] {
            let (status, _, _) = send(
                full_app(db),
                post(auth.clone(), create(bad_name.into(), folder)),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_name} {folder}");
        }
        let foreign = bearer(db, &stranger).await;
        let (status, _, _) = send(
            full_app(db),
            post(foreign.clone(), create("ftp-x-1".into(), "scans")),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "no write access to the storage"
        );
        let app = app_password_basic(db, &owner).await;
        let (status, _, _) = send(
            full_app(db),
            post(app.clone(), create("ftp-x-2".into(), "scans")),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "app passwords manage no credentials"
        );

        let (status, _, body) = send(
            full_app(db),
            request("GET", "/api/user/me/ftp-drops", &auth, Body::empty()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(&name) && !body.contains(&password) && !body.contains("password"));
        let (_, _, body) = send(
            full_app(db),
            request("GET", "/api/user/me/ftp-drops", &foreign, Body::empty()),
        )
        .await;
        assert!(!body.contains(&name), "owner-scoped");

        let id = created["id"].as_str().expect("id");
        let uri = format!("/api/user/me/ftp-drops/{id}");
        let (status, _, _) = send(
            full_app(db),
            request("DELETE", &uri, &foreign, Body::empty()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "another user's drop");
        let (status, _, _) =
            send(full_app(db), request("DELETE", &uri, &auth, Body::empty())).await;
        assert_eq!(status, StatusCode::OK);
        let left = ftp_drop::Entity::find()
            .filter(ftp_drop::Column::UserId.eq(owner.id))
            .all(db)
            .await
            .expect("query");
        assert!(left.is_empty());
        let _ = std::fs::remove_dir_all(root);
    });
}
