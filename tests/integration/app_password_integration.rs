//! ADR 0014 — named per-device app passwords, over HTTP: the
//! `/api/user/me/app-passwords` CRUD (own rows only, token shown once) and
//! authentication with an app password via Basic (WebDAV PROPFIND) and Bearer.

use crate::common;
use uuid::Uuid;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{app_password, user};
use byteburrow::web::{app_password as app_password_web, dav, user as user_web};
use common::*;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};

fn api(db: &DatabaseConnection) -> Router {
    user_web::router()
        .merge(app_password_web::router())
        .with_state(make_state(db.clone()))
}

async fn call(
    db: &DatabaseConnection,
    method: Method,
    uri: &str,
    auth: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, String) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, auth);
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let (status, _, text) = send(api(db), req.body(body).expect("request")).await;
    (status, text)
}

/// Create an app password through the API; returns `(id, token)`.
async fn create(db: &DatabaseConnection, session: &str, name: &str) -> (Uuid, String) {
    let (status, body) = call(
        db,
        Method::POST,
        "/me/app-passwords",
        session,
        Some(serde_json::json!({ "name": name })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["name"], name);
    let token = v["token"].as_str().expect("token").to_string();
    (
        v["id"]
            .as_str()
            .expect("id")
            .parse::<Uuid>()
            .expect("uuid id"),
        token,
    )
}

async fn propfind(db: &DatabaseConnection, storage_id: Uuid, auth: &str) -> StatusCode {
    let req = Request::builder()
        .method(Method::from_bytes(b"PROPFIND").expect("method"))
        .uri(format!("/dav/storage/{storage_id}"))
        .header(header::AUTHORIZATION, auth)
        .header("depth", "1")
        .body(Body::empty())
        .expect("request");
    let app = dav::router().with_state(make_state(db.clone()));
    send(app, req).await.0
}

fn bearer_of(token: &str) -> String {
    format!("Bearer {token}")
}

#[test]
fn create_list_revoke_and_list_never_contains_token() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "ap_crud", "account-pass").await;
        let session = bearer(db, &u).await;

        let (id, token) = create(db, &session, "Pixel DAVx5").await;
        assert!(token.starts_with("bbapp_"));
        assert_eq!(token.len(), "bbapp_".len() + 43);

        let (status, body) = call(db, Method::GET, "/me/app-passwords", &session, None).await;
        assert_eq!(status, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(v["total"], 1);
        assert_eq!(v["items"][0]["id"], id.to_string());
        assert_eq!(v["items"][0]["name"], "Pixel DAVx5");
        assert!(v["items"][0]["last_used_at"].is_null());
        assert!(!body.contains(&token), "list leaks the token");
        assert!(!body.contains("token"), "list carries no token/hash field");

        let uri = format!("/me/app-passwords/{id}");
        let (status, _) = call(db, Method::DELETE, &uri, &session, None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(db, Method::DELETE, &uri, &session, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, body) = call(db, Method::GET, "/me/app-passwords", &session, None).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(v["total"], 0);
    });
}

#[test]
fn blank_name_is_rejected() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "ap_blank", "account-pass").await;
        let session = bearer(db, &u).await;
        let body = Some(serde_json::json!({ "name": "   " }));
        let (status, _) = call(db, Method::POST, "/me/app-passwords", &session, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    });
}

#[test]
fn another_users_app_password_is_not_found_even_for_admin() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ap_owner", "account-pass").await;
        let other = make_user(db, "ap_other", "account-pass").await;
        let mut am: user::ActiveModel = other.clone().into();
        am.admin = Set(true);
        let admin = am.update(db).await.expect("promote");
        let (id, _) = create(db, &bearer(db, &owner).await, "laptop").await;

        let admin_session = bearer(db, &admin).await;
        let uri = format!("/me/app-passwords/{id}");
        let (status, _) = call(db, Method::DELETE, &uri, &admin_session, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, body) = call(db, Method::GET, "/me/app-passwords", &admin_session, None).await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(v["total"], 0, "admin does not see others' app passwords");

        let row = app_password::Entity::find_by_id(id)
            .one(db)
            .await
            .expect("query");
        assert!(row.is_some(), "owner's row untouched");
    });
}

#[test]
fn dav_propfind_with_basic_username_and_app_password() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "ap_dav", "account-pass").await;
        let (stor, _root) = make_storage(db, &u).await;
        let (id, token) = create(db, &bearer(db, &u).await, "phone").await;

        let status = propfind(db, stor.id, &basic(&u.username, &token)).await;
        assert_eq!(status, StatusCode::MULTI_STATUS);

        let row = app_password::Entity::find_by_id(id)
            .one(db)
            .await
            .expect("query")
            .expect("row");
        assert!(row.last_used_at.is_some(), "use is recorded");
    });
}

#[test]
fn bearer_app_password_authenticates() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "ap_bearer", "account-pass").await;
        let (_, token) = create(db, &bearer(db, &u).await, "script").await;

        let (status, body) = call(db, Method::GET, "/me", &bearer_of(&token), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(&u.username));
    });
}

#[test]
fn revoked_app_password_is_rejected_immediately() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "ap_revoke", "account-pass").await;
        let (stor, _root) = make_storage(db, &u).await;
        let session = bearer(db, &u).await;
        let (id, token) = create(db, &session, "old phone").await;
        let basic_auth = basic(&u.username, &token);
        assert_eq!(
            propfind(db, stor.id, &basic_auth).await,
            StatusCode::MULTI_STATUS
        );

        let uri = format!("/me/app-passwords/{id}");
        let (status, _) = call(db, Method::DELETE, &uri, &session, None).await;
        assert_eq!(status, StatusCode::OK);

        assert_eq!(
            propfind(db, stor.id, &basic_auth).await,
            StatusCode::UNAUTHORIZED
        );
        let (status, _) = call(db, Method::GET, "/me", &bearer_of(&token), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn disabled_user_app_password_is_unauthorized() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "ap_disabled", "account-pass").await;
        let (stor, _root) = make_storage(db, &u).await;
        let (_, token) = create(db, &bearer(db, &u).await, "phone").await;

        let mut am: user::ActiveModel = u.clone().into();
        am.enabled = Set(false);
        am.update(db).await.expect("disable");

        assert_eq!(
            propfind(db, stor.id, &basic(&u.username, &token)).await,
            StatusCode::UNAUTHORIZED
        );
        let (status, _) = call(db, Method::GET, "/me", &bearer_of(&token), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn wrong_username_with_valid_app_password_is_unauthorized() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "ap_owner2", "account-pass").await;
        let other = make_user(db, "ap_wrong", "account-pass").await;
        let (_, token) = create(db, &bearer(db, &u).await, "phone").await;

        let (status, _) = call(
            db,
            Method::GET,
            "/me",
            &basic(&other.username, &token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn prefixed_password_never_falls_back_to_account_password() {
    runtime().block_on(async {
        let db = test_db().await;
        // An account password that merely looks like an app password must
        // not be accepted through the app-password path.
        let u = make_user(db, "ap_prefix", "bbapp_account-pass").await;
        let (status, _) = call(
            db,
            Method::GET,
            "/me",
            &basic(&u.username, "bbapp_account-pass"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    });
}
