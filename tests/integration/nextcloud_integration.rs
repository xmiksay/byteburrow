//! ADR 0017 (#95): the request sequence of the Nextcloud Android app,
//! replayed against the Nextcloud-compatible surface — status.php, the
//! `index.php/204` connectivity check, capabilities, Login Flow v2 (start,
//! browser sign-in and grant, poll),
//! cloud/user, PROPFIND of the virtual root and a storage with the app's
//! `oc:`/`nc:` properties, a small photo PUT and a chunked v2 upload of a
//! multi-chunk video assembled by `MOVE .file`.

use crate::common;
use axum::body::Body;
use axum::http::StatusCode;
use byteburrow::entity::{app_password, entry};
use common::nextcloud::*;
use common::*;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use sha2::{Digest, Sha256};

/// One 64 KiB block of the test pattern `seed`.
fn block(seed: u8) -> Vec<u8> {
    (0..64 * 1024)
        .map(|i| (i as u8).wrapping_add(seed))
        .collect()
}

/// `count` blocks of `seed`, produced lazily one block at a time.
fn streamed(count: usize, seed: u8) -> Body {
    let b = block(seed);
    Body::from_stream(futures_util::stream::iter((0..count).map(move |_| {
        Ok::<_, std::io::Error>(axum::body::Bytes::from(b.clone()))
    })))
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("json ({e}): {text}"))
}

/// Path of a URL the server returned (`http://localhost:3000/x` → `/x`).
fn path_of(url: &str) -> String {
    let base = byteburrow::config::Config::get().base_url.clone();
    url.strip_prefix(base.trim_end_matches('/'))
        .unwrap_or_else(|| panic!("{url} is not under {base}"))
        .to_string()
}

#[test]
fn android_app_request_sequence() {
    runtime().block_on(async {
        let db = test_db().await;
        let app = full_app(db);
        let user = make_user(db, "ncapp", "account-pw-1").await;
        let (stor, root) = make_storage(db, &user).await;
        std::fs::write(root.join("existing.txt"), b"hello").unwrap();

        // 1. Discovery.
        let (status, _, text) = send(
            app.clone(),
            nc_request("GET", "/status.php", None, &[], Body::empty()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let v = json(&text);
        assert_eq!(v["installed"], true);
        assert!(v["version"].as_str().unwrap().starts_with("30."));
        // The connectivity check: an empty 204, else the app sees a captive
        // portal and holds its uploads back.
        for method in ["GET", "HEAD"] {
            let (status, _, text) = send(
                app.clone(),
                nc_request(method, "/index.php/204", None, &[], Body::empty()),
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{method}");
            assert!(text.is_empty(), "{method}: {text}");
        }

        let caps_uri = "/ocs/v2.php/cloud/capabilities?format=json";
        let (status, _, text) = send(
            app.clone(),
            nc_request("GET", caps_uri, None, &[], Body::empty()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let v = json(&text);
        assert_eq!(v["ocs"]["meta"]["statuscode"], 200);
        assert_eq!(
            v["ocs"]["data"]["capabilities"]["files"]["bigfilechunking"],
            true
        );
        assert_eq!(v["ocs"]["data"]["capabilities"]["core"]["pollinterval"], 60);
        // OCS v1 in XML when JSON is not asked for.
        let (_, headers, xml) = send(
            app.clone(),
            nc_request(
                "GET",
                "/ocs/v1.php/cloud/capabilities",
                None,
                &[],
                Body::empty(),
            ),
        )
        .await;
        assert!(headers["content-type"].to_str().unwrap().contains("xml"));
        assert!(xml.contains("<statuscode>100</statuscode>"), "{xml}");
        assert!(
            xml.contains("<bigfilechunking>1</bigfilechunking>"),
            "{xml}"
        );

        // 2. Login Flow v2: start.
        let (status, _, text) = send(
            app.clone(),
            nc_request("POST", "/index.php/login/v2", None, &[], Body::empty()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let v = json(&text);
        let poll_token = v["poll"]["token"].as_str().unwrap().to_string();
        let poll_path = path_of(v["poll"]["endpoint"].as_str().unwrap());
        let login_path = path_of(v["login"].as_str().unwrap());
        assert_eq!(poll_path, "/index.php/login/v2/poll");
        let poll = || {
            nc_request(
                "POST",
                &poll_path,
                None,
                &[("content-type", "application/x-www-form-urlencoded")],
                form(&[("token", &poll_token)]),
            )
        };
        assert_eq!(send(app.clone(), poll()).await.0, StatusCode::NOT_FOUND);

        // The browser: the page, a wrong password, then the right one.
        let browser = |method: &str, body: Body| {
            let mut req = axum::http::Request::builder()
                .method(method)
                .uri(&login_path)
                .header("sec-fetch-site", "same-origin");
            if method == "POST" {
                req = req.header("content-type", "application/x-www-form-urlencoded");
            }
            req.body(body).unwrap()
        };
        let (status, _, page) = send(app.clone(), browser("GET", Body::empty())).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("Nextcloud-android"), "device named: {page}");
        let nonce = page_nonce(&page);
        let login = |pw: &str| {
            form(&[
                ("action", "login"),
                ("nonce", &nonce),
                ("user", &user.username),
                ("password", pw),
            ])
        };
        let (status, _, page) = send(app.clone(), browser("POST", login("wrong-pw"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{page}");
        let (status, _, page) = send(app.clone(), browser("POST", login("account-pw-1"))).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert!(page.contains("Grant access to"), "{page}");
        assert!(
            page.contains("This request was started from"),
            "origin shown: {page}"
        );
        let grant_nonce = page_nonce(&page);
        assert_ne!(grant_nonce, nonce, "nonce rotates after sign-in");
        // The URL alone does not continue the flow: no nonce is shown again.
        let (_, _, page) = send(app.clone(), browser("GET", Body::empty())).await;
        assert!(!page.contains("name=\"nonce\""), "{page}");
        let (status, _, _) = send(
            app.clone(),
            browser(
                "POST",
                form(&[("action", "grant"), ("nonce", &grant_nonce)]),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Poll: the credentials, once.
        let (status, _, text) = send(app.clone(), poll()).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let v = json(&text);
        assert_eq!(v["loginName"], user.username.as_str());
        let app_pw = v["appPassword"].as_str().unwrap().to_string();
        assert!(app_pw.starts_with("bbapp_"));
        assert_ne!(app_pw, "account-pw-1");
        assert_eq!(send(app.clone(), poll()).await.0, StatusCode::NOT_FOUND);
        let rows = app_password::Entity::find()
            .filter(app_password::Column::UserId.eq(user.id))
            .all(db)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, ANDROID_UA);
        let auth = basic(&user.username, &app_pw);

        // 3. The user.
        let (status, _, text) = send(
            app.clone(),
            nc_request(
                "GET",
                "/ocs/v2.php/cloud/user?format=json",
                Some(&auth),
                &[],
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(json(&text)["ocs"]["data"]["id"], user.username.as_str());

        // 4. PROPFIND the virtual root and the storage folder.
        let files = format!("/remote.php/dav/files/{}", user.username);
        let propfind = |uri: String| {
            nc_request(
                "PROPFIND",
                &uri,
                Some(&auth),
                &[("depth", "1")],
                Body::from(ANDROID_PROPFIND),
            )
        };
        let (status, _, xml) = send(app.clone(), propfind(format!("{files}/"))).await;
        assert_eq!(status, StatusCode::MULTI_STATUS, "{xml}");
        let folder = format!("{files}/{}/", stor.name);
        assert!(xml.contains(&format!("<D:href>{folder}</D:href>")), "{xml}");
        assert!(
            xml.contains("<oc:permissions>G</oc:permissions>"),
            "root read-only: {xml}"
        );
        assert!(
            xml.contains("<oc:permissions>GCK</oc:permissions>"),
            "folder writable: {xml}"
        );
        assert!(
            xml.contains("<nc:has-preview>false</nc:has-preview>"),
            "{xml}"
        );
        assert!(xml.contains("rich-workspace"), "unknown prop echoed: {xml}");
        assert!(xml.contains("404 Not Found"), "{xml}");

        let (status, _, xml) = send(app.clone(), propfind(folder.clone())).await;
        assert_eq!(status, StatusCode::MULTI_STATUS, "{xml}");
        assert!(
            xml.contains(&format!("<D:href>{folder}existing.txt</D:href>")),
            "{xml}"
        );
        assert!(xml.contains("<oc:fileid>"), "{xml}");
        assert!(
            xml.contains("<oc:permissions>GDNVW</oc:permissions>"),
            "{xml}"
        );

        // 5. The upload folder, chosen inside the storage, and a photo.
        for dir in ["InstantUpload", "InstantUpload/Camera"] {
            let (status, _, text) = send(
                app.clone(),
                nc_request(
                    "MKCOL",
                    &format!("{folder}{dir}"),
                    Some(&auth),
                    &[],
                    Body::empty(),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{dir}: {text}");
        }
        let photo = b"\xff\xd8\xff\xe0 not really a jpeg";
        let (status, headers, text) = send(
            app.clone(),
            nc_request(
                "PUT",
                &format!("{folder}InstantUpload/Camera/IMG_0001.jpg"),
                Some(&auth),
                &[("oc-total-length", &photo.len().to_string())],
                Body::from(photo.to_vec()),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert!(headers.contains_key("oc-fileid") && headers.contains_key("oc-etag"));
        let row = entry_row(db, stor.id, "InstantUpload/Camera/IMG_0001.jpg")
            .await
            .expect("photo row");
        assert_eq!(row.hash.as_deref(), Some(Sha256::digest(photo).as_slice()));

        // 6. Chunked upload v2 of a "video": three 6 MiB chunks + a tail.
        let uploads = format!(
            "/remote.php/dav/uploads/{}/d41d8cd98f00b204e9800998ecf8427e",
            user.username
        );
        let dest = format!("http://localhost:3000{folder}InstantUpload/Camera/VID_0001.mp4");
        let (status, _, text) = send(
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
        assert_eq!(status, StatusCode::CREATED, "{text}");
        let (status, _, xml) = send(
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
        assert_eq!(status, StatusCode::MULTI_STATUS, "{xml}");
        assert_eq!(
            xml.matches("<D:response>").count(),
            1,
            "no chunks yet: {xml}"
        );

        // 6 MiB chunks exceed both axum's buffered-body limit and the DAV
        // XML buffer: they can only have been streamed.
        let parts = [(96usize, 1u8), (96, 2), (96, 3), (3, 4)];
        let total: u64 = parts.iter().map(|(n, _)| (n * 64 * 1024) as u64).sum();
        let mut whole = Sha256::new();
        for (i, (count, seed)) in parts.into_iter().enumerate() {
            let b = block(seed);
            for _ in 0..count {
                whole.update(&b);
            }
            let (status, _, text) = send(
                app.clone(),
                nc_request(
                    "PUT",
                    &format!("{uploads}/{:06}", i + 1),
                    Some(&auth),
                    &[
                        ("destination", &dest),
                        ("oc-total-length", &total.to_string()),
                    ],
                    streamed(count, seed),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "chunk {i}: {text}");
        }
        // Resume view: four chunks with their sizes.
        let (_, _, xml) = send(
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
        assert!(xml.contains(&format!("{uploads}/000004")), "{xml}");
        assert!(
            xml.contains(&format!(
                "<D:getcontentlength>{}</D:getcontentlength>",
                96 * 64 * 1024
            )),
            "{xml}"
        );

        let (status, headers, text) = send(
            app.clone(),
            nc_request(
                "MOVE",
                &format!("{uploads}/.file"),
                Some(&auth),
                &[("destination", &dest), ("x-oc-mtime", "1700000000")],
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert!(headers.contains_key("oc-fileid"));
        let video = entry_row(db, stor.id, "InstantUpload/Camera/VID_0001.mp4")
            .await
            .expect("video row");
        assert_eq!(video.size as u64, total);
        assert_eq!(
            video.hash.as_deref(),
            Some(whole.finalize().as_slice()),
            "hashed while assembling"
        );
        assert_eq!(
            std::fs::metadata(root.join("InstantUpload/Camera/VID_0001.mp4"))
                .unwrap()
                .len(),
            total
        );
        // The chunks are gone, and nothing temp is listed or left.
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".byteburrow-upload-")
            })
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let (status, _, _) = send(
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
        assert_eq!(status, StatusCode::NOT_FOUND);

        // 7. The photo reads back.
        let (status, _, text) = send(
            app.clone(),
            nc_request(
                "GET",
                &format!("{folder}InstantUpload/Camera/IMG_0001.jpg"),
                Some(&auth),
                &[],
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text, String::from_utf8_lossy(photo));
        // Rows for the two folders and two files, nothing for temp files.
        let paths: Vec<String> = entry::Entity::find()
            .filter(entry::Column::StorageId.eq(stor.id))
            .all(db)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert!(
            paths.iter().all(|p| !p.contains(".byteburrow-upload-")),
            "{paths:?}"
        );
        assert_eq!(paths.len(), 4, "{paths:?}");
        std::fs::remove_dir_all(root).ok();
    });
}
