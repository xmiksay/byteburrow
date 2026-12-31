//! ADR 0013 — Basic-auth hardening, exercised over HTTP:
//! the verified-credential cache is invalidated by a password change or a
//! disable, an unknown username is a plain 401, and repeated failures are
//! throttled (429 + Retry-After) per username and per client IP on both
//! Basic auth and `POST /login`.

use crate::common;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::auth::Auth;
use byteburrow::entity::user;
use byteburrow::web::user as user_web;
use common::*;
use sea_orm::{ActiveModelTrait, DatabaseConnection, Set};
use std::net::SocketAddr;

/// `GET /me` with Basic credentials, optionally from a given client IP.
async fn me(
    db: &DatabaseConnection,
    user: &str,
    pass: &str,
    ip: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap) {
    let mut req = Request::builder()
        .uri("/me")
        .header(header::AUTHORIZATION, basic(user, pass))
        .body(Body::empty())
        .expect("request");
    if let Some(ip) = ip {
        let addr: SocketAddr = format!("{ip}:4000").parse().expect("addr");
        req.extensions_mut().insert(ConnectInfo(addr));
    }
    let app = user_web::router().with_state(make_state(db.clone()));
    let (status, headers, _) = send(app, req).await;
    (status, headers)
}

async fn login(
    db: &DatabaseConnection,
    user: &str,
    pass: &str,
    ip: &str,
) -> (StatusCode, axum::http::HeaderMap) {
    let body = serde_json::json!({ "username": user, "password": pass }).to_string();
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("request");
    let addr: SocketAddr = format!("{ip}:4000").parse().expect("addr");
    req.extensions_mut().insert(ConnectInfo(addr));
    let app = user_web::router().with_state(make_state(db.clone()));
    let (status, headers, _) = send(app, req).await;
    (status, headers)
}

/// A per-test /16 (the limiter is process-local) so tests running in
/// parallel never share an IP bucket.
fn ip_block() -> (u8, u8) {
    use std::sync::atomic::{AtomicU8, Ordering};
    static NEXT: AtomicU8 = AtomicU8::new(1);
    (10, NEXT.fetch_add(1, Ordering::Relaxed))
}

#[test]
fn password_change_invalidates_cached_basic_credentials() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "chg", "first-pass").await;
        assert_eq!(
            me(db, &u.username, "first-pass", None).await.0,
            StatusCode::OK
        );
        assert_eq!(
            me(db, &u.username, "first-pass", None).await.0,
            StatusCode::OK
        );

        let mut am: user::ActiveModel = u.clone().into();
        am.password = Set(Auth::hash_password_sync("second-pass").expect("hash"));
        am.update(db).await.expect("change password");

        assert_eq!(
            me(db, &u.username, "first-pass", None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            me(db, &u.username, "second-pass", None).await.0,
            StatusCode::OK
        );
    });
}

#[test]
fn disabled_user_rejected_despite_cached_credentials() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "dis", "pass-pass").await;
        assert_eq!(
            me(db, &u.username, "pass-pass", None).await.0,
            StatusCode::OK
        );

        let mut am: user::ActiveModel = u.clone().into();
        am.enabled = Set(false);
        am.update(db).await.expect("disable");

        assert_eq!(
            me(db, &u.username, "pass-pass", None).await.0,
            StatusCode::FORBIDDEN
        );
    });
}

#[test]
fn unknown_user_is_unauthorized() {
    runtime().block_on(async {
        let db = test_db().await;
        let name = format!("sec_nobody_{}", uniq());
        let (status, headers) = me(db, &name, "whatever", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(headers.contains_key(header::WWW_AUTHENTICATE));
    });
}

#[test]
fn repeated_basic_failures_for_a_username_are_rate_limited() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "rl_user", "right-pass").await;
        let (a, b) = ip_block();
        // Spread over distinct IPs: only the per-username bucket fills up.
        for i in 0..10u8 {
            let ip = format!("10.{a}.{b}.{i}");
            let (s, _) = me(db, &u.username, "wrong", Some(&ip)).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "attempt {i}");
        }
        let (s, h) = me(
            db,
            &u.username,
            "right-pass",
            Some(&format!("10.{a}.{b}.200")),
        )
        .await;
        assert_eq!(
            s,
            StatusCode::TOO_MANY_REQUESTS,
            "locked even with the right password"
        );
        assert!(h.contains_key(header::RETRY_AFTER));
    });
}

#[test]
fn repeated_basic_failures_from_an_ip_are_rate_limited() {
    runtime().block_on(async {
        let db = test_db().await;
        let (a, b) = ip_block();
        let ip = format!("10.{a}.{b}.1");
        // Distinct (unknown) usernames: only the per-IP bucket fills up.
        for i in 0..10 {
            let name = format!("sec_rl_ip_{}_{i}", uniq());
            assert_eq!(
                me(db, &name, "x", Some(&ip)).await.0,
                StatusCode::UNAUTHORIZED
            );
        }
        let other = make_user(db, "rl_ip_ok", "fine-pass").await;
        let (s, h) = me(db, &other.username, "fine-pass", Some(&ip)).await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
        assert!(h.contains_key(header::RETRY_AFTER));
        // Another client is unaffected.
        let s = me(
            db,
            &other.username,
            "fine-pass",
            Some(&format!("10.{a}.{b}.2")),
        )
        .await
        .0;
        assert_eq!(s, StatusCode::OK);
    });
}

#[test]
fn repeated_login_failures_for_a_username_are_rate_limited() {
    runtime().block_on(async {
        let db = test_db().await;
        let u = make_user(db, "rl_login", "right-pass").await;
        let (a, b) = ip_block();
        // One attempt per IP keeps the all-attempts login limiter out of play.
        for i in 0..10u8 {
            let (s, _) = login(db, &u.username, "wrong", &format!("10.{a}.{b}.{i}")).await;
            assert_eq!(s, StatusCode::UNAUTHORIZED, "attempt {i}");
        }
        let (s, h) = login(db, &u.username, "right-pass", &format!("10.{a}.{b}.200")).await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
        assert!(h.contains_key(header::RETRY_AFTER));
    });
}
