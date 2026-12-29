//! ADR 0017 (#95) limits around chunked uploads and Basic auth on the
//! Nextcloud-compatible surface: chunk numbers stay in 1..=10000, an upload
//! directory is unreachable through the other doors (REST, WebDAV) even for
//! a user with access to the whole storage, and repeated failed Basic
//! attempts on `/remote.php/dav/files/{user}/` end in 429 (a valid app
//! password still passes).

use crate::common;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::StatusCode;
use byteburrow::web::nextcloud::chunk_dir;
use common::nextcloud::*;
use common::*;
use sea_orm::{ActiveModelTrait, Set};
use std::net::SocketAddr;

fn files(user: &str) -> String {
    format!("/remote.php/dav/files/{user}")
}

#[test]
fn chunk_numbers_stay_in_range() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let user = make_user(db, "ncrange", "pw-12345678").await;
        let (stor, root) = make_storage(db, &user).await;
        let auth = app_password_basic(db, &user).await;
        let dest = format!(
            "http://localhost:3000{}/{}/r.mp4",
            files(&user.username),
            stor.name
        );
        let uploads = format!("/remote.php/dav/uploads/{}/range1", user.username);
        let headers = [("destination", dest.as_str())];
        let mk = nc_request("MKCOL", &uploads, Some(&auth), &headers, Body::empty());
        assert_eq!(send(app.clone(), mk).await.0, StatusCode::CREATED);
        for (name, want) in [
            ("0", StatusCode::BAD_REQUEST),
            ("000000", StatusCode::BAD_REQUEST),
            ("10001", StatusCode::BAD_REQUEST),
            ("10000", StatusCode::CREATED),
            ("000001", StatusCode::CREATED),
        ] {
            let put = nc_request(
                "PUT",
                &format!("{uploads}/{name}"),
                Some(&auth),
                &headers,
                Body::from("x"),
            );
            let (status, _, text) = send(app.clone(), put).await;
            assert_eq!(status, want, "{name}: {text}");
        }
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn upload_directories_are_unreachable_through_other_doors() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let owner = make_user(db, "nctmpown", "pw-12345678").await;
        let member = make_user(db, "nctmpmem", "member-pw-1").await;
        let (stor, root) = make_storage(db, &owner).await;
        byteburrow::entity::group_user::ActiveModel {
            user_id: Set(member.id),
            group_id: Set(stor.default_group),
            admin: Set(false),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("default group member");
        let auth = app_password_basic(db, &owner).await;
        let dest = format!(
            "http://localhost:3000{}/{}/t.mp4",
            files(&owner.username),
            stor.name
        );
        let uploads = format!("/remote.php/dav/uploads/{}/tmp1", owner.username);
        let headers = [("destination", dest.as_str())];
        let mk = nc_request("MKCOL", &uploads, Some(&auth), &headers, Body::empty());
        assert_eq!(send(app.clone(), mk).await.0, StatusCode::CREATED);
        let put = nc_request(
            "PUT",
            &format!("{uploads}/000001"),
            Some(&auth),
            &[("destination", &dest), ("oc-total-length", "5")],
            Body::from("chunk"),
        );
        assert_eq!(send(app.clone(), put).await.0, StatusCode::CREATED);
        let dir = chunk_dir::dir_in(&stor, owner.id, "tmp1");
        let name = dir
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        let chunk = format!("{name}/000001");

        // The member may read and delete anything else in the storage.
        let rest = bearer(db, &member).await;
        let dav = basic(&member.username, "member-pw-1");
        let sid = stor.id;
        for (method, uri, who) in [
            ("GET", format!("/api/storage/{sid}/raw/{chunk}"), &rest),
            ("GET", format!("/dav/storage/{sid}/{chunk}"), &dav),
            ("PROPFIND", format!("/dav/storage/{sid}/{name}"), &dav),
            ("DELETE", format!("/dav/storage/{sid}/{chunk}"), &dav),
            ("DELETE", format!("/dav/storage/{sid}/{name}"), &dav),
            (
                "DELETE",
                format!("/api/storage/{sid}/entries?path={name}"),
                &rest,
            ),
        ] {
            let depth: &[(&str, &str)] = if method == "PROPFIND" {
                &[("depth", "1")]
            } else {
                &[]
            };
            let req = nc_request(method, &uri, Some(who), depth, Body::empty());
            let (status, _, text) = send(app.clone(), req).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {text}");
        }
        assert!(dir.join("000001").is_file(), "the chunk is untouched");

        // The upload itself still assembles.
        let mv = nc_request(
            "MOVE",
            &format!("{uploads}/.file"),
            Some(&auth),
            &headers,
            Body::empty(),
        );
        assert_eq!(send(app.clone(), mv).await.0, StatusCode::CREATED);
        assert_eq!(std::fs::read(root.join("t.mp4")).unwrap(), b"chunk");
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn repeated_failed_basic_attempts_end_in_429() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        // A unique username, and an IP no other suite uses: the limiter is
        // process-wide.
        let user = make_user(db, "ncratelimit", "account-pw-9").await;
        let addr: SocketAddr = "10.95.0.1:4000".parse().expect("addr");
        let top = format!("{}/", files(&user.username));
        let propfind = |auth: &str| {
            let mut req = nc_request(
                "PROPFIND",
                &top,
                Some(auth),
                &[("depth", "0")],
                Body::empty(),
            );
            req.extensions_mut().insert(ConnectInfo(addr));
            req
        };
        let account = basic(&user.username, "account-pw-9");
        let bad_app = basic(&user.username, "bbapp_not-a-real-app-password");
        for i in 0..10 {
            let auth = if i % 2 == 0 { &account } else { &bad_app };
            let (status, _, text) = send(app.clone(), propfind(auth)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "attempt {i}: {text}");
        }
        // The buckets are full: the next failure of either kind is a 429.
        for auth in [&account, &bad_app] {
            let (status, headers, text) = send(app.clone(), propfind(auth)).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{text}");
            assert!(headers.contains_key("retry-after"), "{headers:?}");
        }
        // A valid app password still passes (ADR 0014: the limit only turns
        // a failure's 401 into 429), so the phone keeps uploading.
        let good = app_password_basic(db, &user).await;
        let (status, _, text) = send(app.clone(), propfind(&good)).await;
        assert_eq!(status, StatusCode::MULTI_STATUS, "{text}");
    });
}
