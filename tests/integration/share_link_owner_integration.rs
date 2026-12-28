//! The owner's side of a public link (ADR 0014 decision 6, ADR 0016): the
//! token is read back over a session but never by an app password; editing a
//! share without touching its expiry keeps it; `/s/` revalidates every use —
//! the HTML index and a 304 included.

use crate::common;

use axum::body::Body;
use axum::http::{HeaderName, Method, Request, StatusCode, header};
use common::*;

async fn call(
    db: &sea_orm::DatabaseConnection,
    method: Method,
    uri: &str,
    headers: &[(HeaderName, &str)],
    body: String,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(k, *v);
    }
    send(full_app(db), req.body(Body::from(body)).expect("req")).await
}

fn json(body: &str) -> serde_json::Value {
    serde_json::from_str(body).expect("json")
}

#[test]
fn app_passwords_never_read_a_share_token() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "link_owner", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        std::fs::create_dir_all(root.join("pub")).expect("mkdir");
        let token = public_share(&db, &stor, "pub", false).await;
        let session = bearer(&db, &owner).await;
        let app_pw = app_password_basic(&db, &owner).await;

        let (s, _, body) = call(
            &db,
            Method::GET,
            "/api/shares",
            &[(header::AUTHORIZATION, &session)],
            String::new(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let share = json(&body)
            .as_array()
            .expect("list")
            .iter()
            .find(|s| s["token"] == token.as_str())
            .cloned()
            .expect("the session reads the link");
        let id = common::json_uuid(&share["id"]).expect("id");

        for uri in [
            "/api/shares".to_string(),
            format!("/api/shares/{id}"),
            format!("/api/storage/{}/shares?path=pub", stor.id),
        ] {
            let (s, _, body) = call(
                &db,
                Method::GET,
                &uri,
                &[(header::AUTHORIZATION, &app_pw)],
                String::new(),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{uri}: {body}");
            assert!(!body.contains(&token), "{uri}: {body}");
            assert!(body.contains("\"has_public_link\":true"), "{uri}: {body}");
        }
    });
}

#[test]
fn editing_a_share_keeps_its_expiry_unless_changed() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "exp_owner", "pw").await;
        let peer = make_user(&db, "exp_peer", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        std::fs::create_dir_all(root.join("dir")).expect("mkdir");
        let auth = bearer(&db, &owner).await;
        let h = [(header::AUTHORIZATION, auth.as_str()), (header::CONTENT_TYPE, "application/json")];
        let share = |extra: &str| {
            format!(r#"{{"can_write":false,"public_link":false,"user_ids":["{}"],"group_ids":[]{extra}}}"#, peer.id)
        };

        let uri = format!("/api/storage/{}/shares?path=dir", stor.id);
        let (s, _, body) = call(&db, Method::POST, &uri, &h, share(r#","expires_in_days":7"#)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let created = json(&body);
        let expires = created["expires_at"].clone();
        assert!(expires.is_string(), "{body}");

        // No `expires_in_days`: only the write flag changes.
        let uri = format!("/api/shares/{}", created["id"].as_str().expect("id"));
        let edit = share("").replace(r#""can_write":false"#, r#""can_write":true"#);
        let (s, _, body) = call(&db, Method::PUT, &uri, &h, edit).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body)["expires_at"], expires, "{body}");
        assert_eq!(json(&body)["can_write"], true);

        // An explicit `null` keeps it too.
        let (s, _, body) = call(&db, Method::PUT, &uri, &h, share(r#","expires_in_days":null"#)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(json(&body)["expires_at"], expires, "{body}");

        // Past the 100-year cap: 400, not an overflow panic; nothing changes.
        for days in ["36501", &u64::MAX.to_string()] {
            let extra = format!(r#","expires_in_days":{days}"#);
            let (s, _, body) = call(&db, Method::PUT, &uri, &h, share(&extra)).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{days}: {body}");
            let create = format!("/api/storage/{}/shares?path=dir", stor.id);
            let (s, _, body) = call(&db, Method::POST, &create, &h, share(&extra)).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{days}: {body}");
        }

        let (_, _, body) = call(&db, Method::PUT, &uri, &h, share(r#","expires_in_days":0"#)).await;
        assert!(json(&body)["expires_at"].is_null(), "{body}");
    });
}

#[test]
fn public_links_revalidate_the_index_and_a_304() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "nc_owner", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;
        std::fs::create_dir_all(root.join("pub")).expect("mkdir");
        std::fs::write(root.join("pub/a.txt"), "a").expect("write");
        let token = public_share(&db, &stor, "pub", false).await;

        let (s, h, html) = call(
            &db,
            Method::GET,
            &format!("/s/{token}/"),
            &[],
            String::new(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains("a.txt"), "{html}");
        assert_eq!(h[header::CACHE_CONTROL], "no-cache");

        let uri = format!("/s/{token}/a.txt");
        let (_, h, _) = call(&db, Method::GET, &uri, &[], String::new()).await;
        let etag = h[header::ETAG].to_str().expect("etag").to_string();
        let (s, h, _) = call(
            &db,
            Method::GET,
            &uri,
            &[(header::IF_NONE_MATCH, &etag)],
            String::new(),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_MODIFIED);
        assert_eq!(h[header::CACHE_CONTROL], "no-cache");
    });
}
