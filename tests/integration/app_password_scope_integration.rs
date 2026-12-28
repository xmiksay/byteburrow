//! ADR 0014 — what an app password may *not* do, over the full router
//! (`web::routes()`, i.e. the real `/api` nesting): manage app passwords,
//! change the account password, manage shares, or reach admin endpoints. A
//! stolen device token must stay revocable, so it can never mint or reset a
//! credential, nor a share link that would outlive its revocation.

use crate::common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{app_password, shared, user};
use byteburrow::web;
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};

async fn call(
    db: &DatabaseConnection,
    method: Method,
    uri: &str,
    (name, value): (header::HeaderName, &str),
    body: Option<serde_json::Value>,
) -> (StatusCode, String) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(name, value);
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let app = web::routes().with_state(make_state(db.clone()));
    let (status, _, text) = send(app, req.body(body).expect("request")).await;
    (status, text)
}

fn auth(value: &str) -> (header::HeaderName, &str) {
    (header::AUTHORIZATION, value)
}

/// A user (admin when `admin`) with a session and one app password.
async fn setup(db: &DatabaseConnection, tag: &str, admin: bool) -> (user::Model, String, String) {
    let mut am: user::ActiveModel = make_user(db, tag, "account-pass").await.into();
    am.admin = Set(admin);
    let u = am.update(db).await.expect("update user");
    let session = bearer(db, &u).await;
    let (status, body) = call(
        db,
        Method::POST,
        "/api/user/me/app-passwords",
        auth(&session),
        Some(serde_json::json!({ "name": "phone" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    let token = v["token"].as_str().expect("token").to_string();
    (u, session, token)
}

#[test]
fn full_router_serves_app_passwords_under_api_user_me() {
    runtime().block_on(async {
        let db = test_db().await;
        let (_, session, token) = setup(db, "aps_route", false).await;
        let (status, body) = call(
            db,
            Method::GET,
            "/api/user/me/app-passwords",
            auth(&session),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("\"total\":1"));
        assert!(!body.contains(&token));
    });
}

#[test]
fn app_password_cannot_manage_app_passwords() {
    runtime().block_on(async {
        let db = test_db().await;
        let (u, _, token) = setup(db, "aps_manage", false).await;
        let new = Some(serde_json::json!({ "name": "thief" }));
        for cred in [format!("Bearer {token}"), basic(&u.username, &token)] {
            let uri = "/api/user/me/app-passwords";
            let (status, _) = call(db, Method::POST, uri, auth(&cred), new.clone()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "create via {cred}");
            let (status, _) = call(db, Method::GET, uri, auth(&cred), None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "list via {cred}");
            let (status, _) = call(
                db,
                Method::DELETE,
                &format!("{uri}/{}", uuid::Uuid::now_v7()),
                auth(&cred),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "delete via {cred}");
        }
        // Data access still works.
        let bearer_cred = format!("Bearer {token}");
        let (status, _) = call(db, Method::GET, "/api/user/me", auth(&bearer_cred), None).await;
        assert_eq!(status, StatusCode::OK);
    });
}

#[test]
fn app_password_cannot_change_account_password() {
    runtime().block_on(async {
        let db = test_db().await;
        let (u, _, token) = setup(db, "aps_passwd", false).await;
        let uri = format!("/api/user/{}/password", u.id);
        let body = Some(serde_json::json!({ "password": "taken-over-1" }));
        for cred in [format!("Bearer {token}"), basic(&u.username, &token)] {
            let (status, _) = call(db, Method::POST, &uri, auth(&cred), body.clone()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "via {cred}");
        }
        // The account password is unchanged.
        let (status, _) = call(
            db,
            Method::GET,
            "/api/user/me",
            auth(&basic(&u.username, "account-pass")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    });
}

#[test]
fn admin_app_password_cannot_reach_admin_endpoints() {
    runtime().block_on(async {
        let db = test_db().await;
        let (_, session, token) = setup(db, "aps_admin", true).await;
        let (status, _) = call(db, Method::GET, "/api/user", auth(&session), None).await;
        assert_eq!(status, StatusCode::OK, "session admin may list users");

        let cred = format!("Bearer {token}");
        let (status, _) = call(db, Method::GET, "/api/user", auth(&cred), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let new_user = serde_json::json!({
            "name": "Backdoor", "username": format!("backdoor_{}", uniq()),
            "password": "backdoor-pass", "admin": true,
        });
        let (status, _) = call(db, Method::POST, "/api/user", auth(&cred), Some(new_user)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    });
}

#[test]
fn app_password_is_not_accepted_as_session_cookie() {
    runtime().block_on(async {
        let db = test_db().await;
        let (_, _, token) = setup(db, "aps_cookie", false).await;
        let cookie = format!("session_token={token}");
        let (status, _) = call(
            db,
            Method::GET,
            "/api/user/me",
            (header::COOKIE, &cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn account_password_must_not_look_like_an_app_password() {
    runtime().block_on(async {
        let db = test_db().await;
        let (u, session, _) = setup(db, "aps_prefixpw", false).await;
        let (status, body) = call(
            db,
            Method::POST,
            &format!("/api/user/{}/password", u.id),
            auth(&session),
            Some(serde_json::json!({ "password": "bbapp_looks-like-a-token" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("bbapp_"));
    });
}

#[test]
fn app_password_cannot_manage_shares() {
    runtime().block_on(async {
        let db = test_db().await;
        let (u, session, token) = setup(db, "aps_share", false).await;
        let (stor, root) = make_storage(db, &u).await;
        std::fs::create_dir_all(root.join("docs")).expect("mkdir");
        let share_id = share_dir(db, &stor, "existing", &u, false).await;
        let req = serde_json::json!({
            "can_write": false, "public_link": true, "user_ids": [], "group_ids": [],
        });
        let create_uri = format!("/api/storage/{}/shares?path=docs", stor.id);
        let share_uri = format!("/api/shares/{share_id}");
        for cred in [format!("Bearer {token}"), basic(&u.username, &token)] {
            let (status, _) = call(
                db,
                Method::POST,
                &create_uri,
                auth(&cred),
                Some(req.clone()),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "create via {cred}");
            let (status, _) =
                call(db, Method::PUT, &share_uri, auth(&cred), Some(req.clone())).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "update via {cred}");
            let (status, _) = call(db, Method::DELETE, &share_uri, auth(&cred), None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "delete via {cred}");
        }
        let existing = shared::Entity::find_by_id(share_id)
            .one(db)
            .await
            .expect("query")
            .expect("share untouched");
        assert!(existing.token.is_none(), "no public link minted");

        // The account session may share the same entry.
        let (status, body) = call(db, Method::POST, &create_uri, auth(&session), Some(req)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        std::fs::remove_dir_all(&root).ok();
    });
}

#[test]
fn deleting_a_user_cascades_to_their_app_passwords() {
    runtime().block_on(async {
        let db = test_db().await;
        let (_, admin_session, _) = setup(db, "aps_cascade_admin", true).await;
        let (victim, _, _) = setup(db, "aps_cascade", false).await;
        let owned = app_password::Column::UserId.eq(victim.id);
        let rows = app_password::Entity::find()
            .filter(owned.clone())
            .all(db)
            .await;
        assert_eq!(rows.expect("query").len(), 1);

        let uri = format!("/api/user/{}", victim.id);
        let (status, body) = call(db, Method::DELETE, &uri, auth(&admin_session), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let rows = app_password::Entity::find().filter(owned).all(db).await;
        assert!(rows.expect("query").is_empty(), "app passwords cascade");
    });
}
