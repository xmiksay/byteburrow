//! ADR 0017 (#95) refusals and limits on the Nextcloud-compatible surface:
//! the read-only virtual root, app passwords only (account password, a
//! revoked app password and a mismatched `{user}` are refused), share
//! recipients see their share root, chunk total-length checks, chunks of a
//! revoked writable share (with or without a Destination elsewhere), the
//! stale chunk-directory sweep, a resumed upload outliving it, and the clean
//! 404 of routes the app probes that are not served.

use crate::common;
use axum::body::Body;
use axum::http::StatusCode;
use byteburrow::config::Config;
use byteburrow::entity::{app_password, shared};
use byteburrow::migration::Migrator;
use byteburrow::web::index::encode_segment;
use byteburrow::web::nextcloud::{chunk_dir, chunk_store};
use common::nextcloud::*;
use common::scratch::scratch_db_with;
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use sea_orm_migration::MigratorTrait;
use std::time::{Duration, SystemTime};

fn files(user: &str) -> String {
    format!("/remote.php/dav/files/{user}")
}

#[test]
fn the_virtual_root_is_read_only() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let user = make_user(db, "ncroot", "pw-12345678").await;
        let (stor, root) = make_storage(db, &user).await;
        std::fs::write(root.join("a.jpg"), b"x").unwrap();
        let auth = app_password_basic(db, &user).await;
        let top = files(&user.username);
        let folder = format!("{top}/{}", stor.name);
        let inside = format!("http://localhost:3000{folder}/b.jpg");
        let top_dest = format!("http://localhost:3000{top}/Renamed");

        for (method, uri, headers) in [
            ("PUT", format!("{top}/InstantUpload/x.jpg"), vec![]),
            ("PUT", format!("{top}/x.jpg"), vec![]),
            ("MKCOL", format!("{top}/InstantUpload"), vec![]),
            ("MKCOL", format!("{top}/InstantUpload/Camera"), vec![]),
            ("DELETE", folder.clone(), vec![]),
            (
                "MOVE",
                folder.clone(),
                vec![("destination", inside.as_str())],
            ),
            (
                "MOVE",
                format!("{folder}/a.jpg"),
                vec![("destination", top_dest.as_str())],
            ),
            ("PUT", format!("{top}/"), vec![]),
        ] {
            let req = nc_request(method, &uri, Some(&auth), &headers, Body::from("data"));
            let (status, _, text) = send(app.clone(), req).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {text}");
            assert!(text.contains("read-only"), "{method} {uri}: {text}");
        }
        // MKCOL of a top-level folder that is there: "already exists".
        let req = nc_request("MKCOL", &folder, Some(&auth), &[], Body::empty());
        assert_eq!(
            send(app.clone(), req).await.0,
            StatusCode::METHOD_NOT_ALLOWED
        );
        // Reading a folder that is not there is a plain 404.
        let req = nc_request(
            "PROPFIND",
            &format!("{top}/Nope/"),
            Some(&auth),
            &[],
            Body::empty(),
        );
        assert_eq!(send(app.clone(), req).await.0, StatusCode::NOT_FOUND);
        // A chunked upload aimed at the top level is refused at MKCOL.
        let uploads = format!("/remote.php/dav/uploads/{}/abc", user.username);
        let req = nc_request(
            "MKCOL",
            &uploads,
            Some(&auth),
            &[(
                "destination",
                &format!("http://localhost:3000{top}/VID.mp4"),
            )],
            Body::empty(),
        );
        assert_eq!(send(app.clone(), req).await.0, StatusCode::FORBIDDEN);
        // Nothing was written.
        assert!(root.join("a.jpg").exists());
        assert!(!root.join("b.jpg").exists());
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn only_the_users_own_app_password_is_accepted() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let user = make_user(db, "ncauth", "account-pw-2").await;
        let other = make_user(db, "ncother", "account-pw-3").await;
        let (_stor, root) = make_storage(db, &user).await;
        let top = format!("{}/", files(&user.username));
        let propfind = |auth: &str, uri: &str| {
            nc_request(
                "PROPFIND",
                uri,
                Some(auth),
                &[("depth", "0")],
                Body::empty(),
            )
        };

        // The account password is refused here, though it is correct.
        let account = basic(&user.username, "account-pw-2");
        let (status, headers, text) = send(app.clone(), propfind(&account, &top)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{text}");
        assert!(text.contains("app password"), "{text}");
        assert!(headers.contains_key("www-authenticate"));
        let req = nc_request(
            "GET",
            "/ocs/v2.php/cloud/user?format=json",
            Some(&account),
            &[],
            Body::empty(),
        );
        assert_eq!(send(app.clone(), req).await.0, StatusCode::UNAUTHORIZED);
        // No credentials at all.
        let req = nc_request("PROPFIND", &top, None, &[], Body::empty());
        assert_eq!(send(app.clone(), req).await.0, StatusCode::UNAUTHORIZED);

        // Another user's URL with a valid app password.
        let auth = app_password_basic(db, &user).await;
        let (status, _, _) = send(app.clone(), propfind(&auth, &top)).await;
        assert_eq!(status, StatusCode::MULTI_STATUS);
        let theirs = format!("{}/", files(&other.username));
        assert_eq!(
            send(app.clone(), propfind(&auth, &theirs)).await.0,
            StatusCode::FORBIDDEN
        );
        let uploads = format!("/remote.php/dav/uploads/{}/abc", other.username);
        let req = nc_request("MKCOL", &uploads, Some(&auth), &[], Body::empty());
        assert_eq!(send(app.clone(), req).await.0, StatusCode::FORBIDDEN);
        // Another user's app password under this user's name.
        let theirs_pw = app_password_basic(db, &other).await;
        let (_, pw) = basic_parts(&theirs_pw);
        let mixed = basic(&user.username, &pw);
        assert_eq!(
            send(app.clone(), propfind(&mixed, &top)).await.0,
            StatusCode::UNAUTHORIZED
        );

        // Revoked: the next request fails.
        app_password::Entity::delete_many()
            .filter(app_password::Column::UserId.eq(user.id))
            .exec(db)
            .await
            .unwrap();
        assert_eq!(
            send(app.clone(), propfind(&auth, &top)).await.0,
            StatusCode::UNAUTHORIZED
        );
        std::fs::remove_dir_all(root).ok();
    });
}

/// `(user, password)` of a Basic header value.
fn basic_parts(header: &str) -> (String, String) {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(header.trim_start_matches("Basic "))
        .expect("base64");
    let s = String::from_utf8(raw).expect("utf8");
    let (u, p) = s.split_once(':').expect("colon");
    (u.to_string(), p.to_string())
}

#[test]
fn a_share_recipient_sees_the_shared_folder() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let owner = make_user(db, "ncowner", "pw-12345678").await;
        let recipient = make_user(db, "ncrecip", "pw-12345678").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::create_dir_all(root.join("family/2024")).unwrap();
        std::fs::create_dir_all(root.join("private")).unwrap();
        std::fs::write(root.join("family/2024/a.jpg"), b"a").unwrap();
        share_dir(db, &stor, "family", &recipient, true).await;
        let auth = app_password_basic(db, &recipient).await;
        let top = files(&recipient.username);

        let req = nc_request(
            "PROPFIND",
            &format!("{top}/"),
            Some(&auth),
            &[("depth", "1")],
            Body::from(ANDROID_PROPFIND),
        );
        let (status, _, xml) = send(app.clone(), req).await;
        assert_eq!(status, StatusCode::MULTI_STATUS, "{xml}");
        // A share root is always named after its folder too, so sharing
        // another folder of the storage later renames nothing.
        let folder = format!(
            "{top}/{}",
            encode_segment(&format!("{} (family)", stor.name))
        );
        assert!(
            xml.contains(&format!("<D:href>{folder}/</D:href>")),
            "{xml}"
        );
        // The folder is the share root: its content is the shared subtree.
        let req = nc_request(
            "PROPFIND",
            &format!("{folder}/"),
            Some(&auth),
            &[("depth", "1")],
            Body::empty(),
        );
        let (status, _, xml) = send(app.clone(), req).await;
        assert_eq!(status, StatusCode::MULTI_STATUS, "{xml}");
        assert!(xml.contains(&format!("{folder}/2024/")), "{xml}");
        assert!(!xml.contains("private"), "{xml}");
        // Writable share: a photo goes in.
        let req = nc_request(
            "PUT",
            &format!("{folder}/2024/b.jpg"),
            Some(&auth),
            &[],
            Body::from("b"),
        );
        assert_eq!(send(app.clone(), req).await.0, StatusCode::CREATED);
        assert!(root.join("family/2024/b.jpg").exists());
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn chunk_totals_are_verified() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let user = make_user(db, "nctotal", "pw-12345678").await;
        let (stor, root) = make_storage(db, &user).await;
        let auth = app_password_basic(db, &user).await;
        let dest = format!(
            "http://localhost:3000{}/{}/v.mp4",
            files(&user.username),
            stor.name
        );
        let uploads = format!("/remote.php/dav/uploads/{}/totals1", user.username);
        let mk = nc_request(
            "MKCOL",
            &uploads,
            Some(&auth),
            &[("destination", &dest)],
            Body::empty(),
        );
        assert_eq!(send(app.clone(), mk).await.0, StatusCode::CREATED);

        // Announced over MAX_UPLOAD_BYTES: 413 before any byte is stored.
        let huge = (Config::get().max_upload_bytes + 1).to_string();
        let put = nc_request(
            "PUT",
            &format!("{uploads}/000001"),
            Some(&auth),
            &[("destination", &dest), ("oc-total-length", &huge)],
            Body::from("abc"),
        );
        assert_eq!(
            send(app.clone(), put).await.0,
            StatusCode::PAYLOAD_TOO_LARGE
        );

        // Announced 10, sent 3: the assembly refuses the mismatch.
        let put = nc_request(
            "PUT",
            &format!("{uploads}/000001"),
            Some(&auth),
            &[("destination", &dest), ("oc-total-length", "10")],
            Body::from("abc"),
        );
        assert_eq!(send(app.clone(), put).await.0, StatusCode::CREATED);
        let mv = nc_request(
            "MOVE",
            &format!("{uploads}/.file"),
            Some(&auth),
            &[("destination", &dest)],
            Body::empty(),
        );
        let (status, _, text) = send(app.clone(), mv).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(!root.join("v.mp4").exists());
        // Without any OC-Total-Length a gap in the chunks would go unseen:
        // assembling needs one.
        let other = format!("/remote.php/dav/uploads/{}/nototal", user.username);
        let mk = nc_request(
            "MKCOL",
            &other,
            Some(&auth),
            &[("destination", &dest)],
            Body::empty(),
        );
        assert_eq!(send(app.clone(), mk).await.0, StatusCode::CREATED);
        for n in ["000001", "000003"] {
            let put = nc_request(
                "PUT",
                &format!("{other}/{n}"),
                Some(&auth),
                &[],
                Body::from("abc"),
            );
            assert_eq!(send(app.clone(), put).await.0, StatusCode::CREATED);
        }
        let mv = nc_request(
            "MOVE",
            &format!("{other}/.file"),
            Some(&auth),
            &[("destination", &dest)],
            Body::empty(),
        );
        let (status, _, text) = send(app.clone(), mv).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("OC-Total-Length"), "{text}");
        assert!(!root.join("v.mp4").exists());
        // A chunk name must be a number; DELETE cancels the upload.
        let put = nc_request(
            "PUT",
            &format!("{uploads}/x1"),
            Some(&auth),
            &[],
            Body::from("x"),
        );
        assert_eq!(send(app.clone(), put).await.0, StatusCode::BAD_REQUEST);
        let del = nc_request("DELETE", &uploads, Some(&auth), &[], Body::empty());
        assert_eq!(send(app.clone(), del).await.0, StatusCode::NO_CONTENT);
        let access = byteburrow::web::access::ContentAccess::load(
            &byteburrow::auth::Auth::new(user.clone()),
            db,
        )
        .await
        .unwrap();
        let storages = chunk_store::user_storages(&access, db).await.unwrap();
        assert!(
            chunk_store::find(&storages, db, user.id, "totals1")
                .await
                .is_empty()
        );
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn stale_chunk_directories_are_swept() {
    runtime().block_on(async {
        let db = test_db().await;
        let user = make_user(db, "ncsweep", "pw-12345678").await;
        let (stor, root) = make_storage(db, &user).await;
        let stale = chunk_dir::dir_in(&stor, user.id, "old");
        let fresh = chunk_dir::dir_in(&stor, user.id, "new");
        for dir in [&stale, &fresh] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("000001"), b"chunk").unwrap();
        }
        let old = SystemTime::now() - Duration::from_secs(25 * 3600);
        std::fs::File::open(&stale)
            .unwrap()
            .set_modified(old)
            .unwrap();

        let removed = chunk_store::sweep_stale(db, SystemTime::now())
            .await
            .unwrap();
        assert!(removed >= 1);
        assert!(!stale.exists(), "a day-old upload is swept");
        assert!(fresh.exists(), "an upload in progress is kept");
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn a_resumed_upload_outlives_the_sweep() {
    runtime().block_on(async {
        // Its own database: another suite's sweep must not see the aged
        // directory before this MKCOL does.
        let (_scratch, scratch) = scratch_db_with(test_db().await, 2).await;
        Migrator::up(&scratch, None).await.expect("migrate scratch");
        let db = &scratch;
        let app = full_app(db);
        let user = make_user(db, "ncresume", "pw-12345678").await;
        let (stor, root) = make_storage(db, &user).await;
        let auth = app_password_basic(db, &user).await;
        let dir = chunk_dir::dir_in(&stor, user.id, "resume1");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("000001"), b"chunk").unwrap();
        let old = SystemTime::now() - Duration::from_secs(25 * 3600);
        std::fs::File::open(&dir)
            .unwrap()
            .set_modified(old)
            .unwrap();

        // The app resumes: MKCOL finds the directory (405) and makes it
        // fresh, so the sweep that MKCOL may start keeps it.
        let dest = format!(
            "http://localhost:3000{}/{}/v.mp4",
            files(&user.username),
            encode_segment(&stor.name)
        );
        let uri = format!("/remote.php/dav/uploads/{}/resume1", user.username);
        let mk = nc_request(
            "MKCOL",
            &uri,
            Some(&auth),
            &[("destination", &dest)],
            Body::empty(),
        );
        assert_eq!(
            send(app.clone(), mk).await.0,
            StatusCode::METHOD_NOT_ALLOWED
        );
        chunk_store::sweep_stale(db, SystemTime::now())
            .await
            .unwrap();
        assert!(dir.join("000001").exists(), "the resumed upload is kept");
        std::fs::remove_dir_all(root).ok();
        scratch.close().await.expect("close scratch database");
    });
}

#[test]
fn a_writable_share_inside_a_read_only_one_is_writable() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let owner = make_user(db, "ncnestown", "pw-12345678").await;
        let recipient = make_user(db, "ncnestrec", "pw-12345678").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("a/c")).unwrap();
        share_dir(db, &stor, "a", &recipient, false).await;
        share_dir(db, &stor, "a/b", &recipient, true).await;
        let auth = app_password_basic(db, &recipient).await;
        let folder = format!(
            "{}/{}",
            files(&recipient.username),
            encode_segment(&format!("{} (a)", stor.name))
        );
        let req = nc_request(
            "PROPFIND",
            &format!("{folder}/"),
            Some(&auth),
            &[("depth", "1")],
            Body::from(ANDROID_PROPFIND),
        );
        let (status, _, xml) = send(app.clone(), req).await;
        assert_eq!(status, StatusCode::MULTI_STATUS, "{xml}");
        let perms = |name: &str| {
            let at = xml
                .find(&format!("<D:href>{folder}/{name}/</D:href>"))
                .unwrap_or_else(|| panic!("{name} listed: {xml}"));
            let rest = &xml[at..];
            let start = rest.find("<oc:permissions>").expect("permissions") + 16;
            let end = rest[start..].find('<').expect("end");
            rest[start..start + end].to_string()
        };
        assert_eq!(perms("b"), "GDNVCK", "the writable share: {xml}");
        assert_eq!(perms("c"), "G", "read-only: {xml}");
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn pending_chunked_uploads_are_capped_per_user() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let user = make_user(db, "nccap", "pw-12345678").await;
        let (stor, root) = make_storage(db, &user).await;
        let auth = app_password_basic(db, &user).await;
        let dest = format!(
            "http://localhost:3000{}/{}/v.mp4",
            files(&user.username),
            stor.name
        );
        let mkcol = |id: String| {
            nc_request(
                "MKCOL",
                &format!("/remote.php/dav/uploads/{}/{id}", user.username),
                Some(&auth),
                &[("destination", &dest)],
                Body::empty(),
            )
        };
        for i in 0..chunk_dir::MAX_PENDING {
            let (status, _, text) = send(app.clone(), mkcol(format!("cap{i}"))).await;
            assert_eq!(status, StatusCode::CREATED, "{i}: {text}");
        }
        let (status, _, text) = send(app.clone(), mkcol("capover".into())).await;
        assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{text}");
        // Re-creating one of the pending uploads is not a new one.
        let (status, _, _) = send(app.clone(), mkcol("cap0".into())).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn a_hostile_device_name_is_escaped_on_the_login_page() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let start = axum::http::Request::builder()
            .method("POST")
            .uri("/index.php/login/v2")
            .header("user-agent", "<script>alert(1)</script>")
            .body(Body::empty())
            .unwrap();
        let (status, _, text) = send(app.clone(), start).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let base = Config::get().base_url.trim_end_matches('/').to_string();
        let login = v["login"]
            .as_str()
            .unwrap()
            .strip_prefix(&base)
            .unwrap()
            .to_string();
        let page = axum::http::Request::builder()
            .uri(&login)
            .body(Body::empty())
            .unwrap();
        let (status, _, html) = send(app.clone(), page).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("&lt;script&gt;alert(1)"), "{html}");
        assert!(!html.contains("<script>"), "{html}");
    });
}

#[test]
fn a_chunk_without_destination_needs_write_access_still() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let owner = make_user(db, "ncrevown", "pw-12345678").await;
        let recipient = make_user(db, "ncrevrec", "pw-12345678").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::create_dir_all(root.join("up")).unwrap();
        let share = share_dir(db, &stor, "up", &recipient, true).await;
        let auth = app_password_basic(db, &recipient).await;
        let dest = format!(
            "http://localhost:3000{}/{}/v.mp4",
            files(&recipient.username),
            encode_segment(&format!("{} (up)", stor.name))
        );
        let uploads = format!("/remote.php/dav/uploads/{}/revoked1", recipient.username);
        let mk = nc_request(
            "MKCOL",
            &uploads,
            Some(&auth),
            &[("destination", &dest)],
            Body::empty(),
        );
        assert_eq!(send(app.clone(), mk).await.0, StatusCode::CREATED);
        let chunk = |n: &str| {
            nc_request(
                "PUT",
                &format!("{uploads}/{n}"),
                Some(&auth),
                &[],
                Body::from("abc"),
            )
        };
        assert_eq!(
            send(app.clone(), chunk("000001")).await.0,
            StatusCode::CREATED
        );

        // The share turns read-only: no more chunks fill the disk.
        let mut active: shared::ActiveModel = shared::Entity::find_by_id(share)
            .one(db)
            .await
            .unwrap()
            .expect("share")
            .into();
        active.can_write = Set(false);
        active.update(db).await.unwrap();
        let (status, _, text) = send(app.clone(), chunk("000002")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        let dir = chunk_dir::dir_in(&stor, recipient.id, "revoked1");
        assert!(!dir.join("000002").exists());

        // Nor does a Destination in another, writable storage reopen it:
        // the upload's own storage is checked.
        let (own, own_root) = make_storage(db, &recipient).await;
        let elsewhere = format!(
            "http://localhost:3000{}/{}/v.mp4",
            files(&recipient.username),
            encode_segment(&own.name)
        );
        let put = nc_request(
            "PUT",
            &format!("{uploads}/000003"),
            Some(&auth),
            &[("destination", &elsewhere)],
            Body::from("abc"),
        );
        let (status, _, text) = send(app.clone(), put).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        assert!(!dir.join("000003").exists());
        assert!(!chunk_dir::dir_in(&own, recipient.id, "revoked1").exists());
        std::fs::remove_dir_all(root).ok();
        std::fs::remove_dir_all(own_root).ok();
    });
}

#[test]
fn unserved_nextcloud_routes_are_a_clean_404() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        // OCS: the envelope the app parses, status code 998.
        let uri = "/ocs/v2.php/apps/notifications/api/v2/notifications?format=json";
        let (status, _, text) = send(
            app.clone(),
            nc_request("GET", uri, None, &[], Body::empty()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
        let v: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(v["ocs"]["meta"]["statuscode"], 998);
        let uri = "/ocs/v1.php/cloud/users/someone";
        let (status, headers, xml) = send(
            app.clone(),
            nc_request("GET", uri, None, &[], Body::empty()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(headers["content-type"].to_str().unwrap().contains("xml"));
        assert!(xml.contains("<statuscode>998</statuscode>"), "{xml}");
        // Other trees: a 404, never the SPA's HTML.
        for uri in [
            "/remote.php/dav/",
            "/remote.php/dav/avatars/x/64.png",
            "/index.php/apps/x",
        ] {
            let (status, headers, text) = send(
                app.clone(),
                nc_request("GET", uri, None, &[], Body::empty()),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {text}");
            let ct = headers["content-type"].to_str().unwrap();
            assert!(!ct.contains("html"), "{uri}: {ct}");
        }
    });
}
