//! Integration tests for the H16 share-token lookup throttle
//! (`rate_limit::share_token_lookup`).
//!
//! Mounts handlers that run the real throttle around stand-in lookups and
//! drives them over HTTP, proving that:
//!  - only failed lookups count, so a valid link is never throttled — not
//!    even with more requests in flight than the miss budget;
//!  - once an IP is over its budget of misses, every token request from it
//!    gets 429 with `Retry-After`, keyed per IP;
//!  - a request cancelled mid-lookup (client gone) leaves no trace.
//!
//! No database is required: `/hit` stands for a resolved token, `/miss` for an
//! unknown one, `/pending` for a lookup that never finishes. Because the
//! limiter is a process-global `OnceLock`, each test uses IPs of its own.

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, extract::Path};
use byteburrow::config::Config;
use byteburrow::web::rate_limit::share_token_lookup;
use byteburrow::web::{ApiError, not_found_msg};
use std::net::SocketAddr;
use std::sync::{Arc, Once};
use std::time::Duration;
use tower::ServiceExt;

static CONFIG_INIT: Once = Once::new();

/// `Config::set` may only run once per process; guard it so this test file and
/// the other integration tests cooperate. The middleware only reads
/// `trust_forwarded_headers` (false here, so the TCP peer IP is used), which is
/// why a stub config is sufficient.
fn ensure_config() {
    CONFIG_INIT.call_once(|| {
        let config = Config::from_vars([
            ("BYTEBURROW__DATABASE_URL", "postgres://unused"),
            (
                "BYTEBURROW__SECRET_KEY",
                byteburrow::config::TEST_SECRET_KEY,
            ),
        ])
        .expect("test config");
        Config::set(Arc::new(config));
    });
}

/// The stand-in lookup each route runs inside the throttle.
async fn lookup(kind: &str) -> Result<(), ApiError> {
    match kind {
        // Still looking the token up while the others arrive.
        "hit" => {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(())
        }
        "miss" => Err(not_found_msg("Share not found")),
        _ => std::future::pending().await,
    }
}

async fn handler(
    Path(kind): Path<String>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Response {
    let ci = connect_info.map(|Extension(c)| c.0);
    match share_token_lookup(&headers, ci, lookup(&kind)).await {
        Ok(()) => "ok".into_response(),
        Err(response) => response,
    }
}

fn test_router() -> Router {
    Router::new().route("/{kind}", get(handler))
}

/// A request to `uri` whose `ConnectInfo` extension carries the given client
/// IP, matching how `axum::serve(... into_make_service_with_connect_info)`
/// injects it in production (`trust_forwarded_headers` is false here).
fn request_from(ip: &str, uri: &str) -> Request<Body> {
    let addr: std::net::SocketAddr = format!("{ip}:0").parse().unwrap();
    Request::builder()
        .uri(uri)
        .extension(axum::extract::ConnectInfo(addr))
        .body(Body::empty())
        .unwrap()
}

async fn status(app: &Router, ip: &str, uri: &str) -> StatusCode {
    app.clone()
        .oneshot(request_from(ip, uri))
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn valid_links_are_never_throttled_however_many_are_in_flight() {
    ensure_config();
    let app = test_router();
    // More lookups in flight at once than the miss budget (60): a video
    // player seeking, `wget -r` over a folder.
    let calls = (0..80).map(|_| status(&app, "10.0.0.1", "/hit"));
    let statuses = futures_util::future::join_all(calls).await;
    assert!(
        statuses.iter().all(|s| *s == StatusCode::OK),
        "{statuses:?}"
    );
    assert_eq!(status(&app, "10.0.0.1", "/hit").await, StatusCode::OK);
}

#[tokio::test]
async fn over_limit_misses_return_429_with_retry_after() {
    ensure_config();
    let app = test_router();

    // The first SHARE_MAX (60) misses pass through; then every request from
    // that IP — even one for a valid token — is throttled with 429.
    for _ in 0..60 {
        assert_eq!(
            status(&app, "10.0.0.2", "/miss").await,
            StatusCode::NOT_FOUND
        );
    }
    for uri in ["/miss", "/hit"] {
        let blocked = app
            .clone()
            .oneshot(request_from("10.0.0.2", uri))
            .await
            .unwrap();
        assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS, "{uri}");
        let retry_after = blocked
            .headers()
            .get(header::RETRY_AFTER)
            .expect("429 must carry a Retry-After header");
        // The configured window is 60 s, so Retry-After advertises 60.
        assert_eq!(retry_after.to_str().unwrap(), "60");
    }
}

#[tokio::test]
async fn limits_are_keyed_per_ip() {
    ensure_config();
    let app = test_router();
    for _ in 0..60 {
        status(&app, "10.0.0.3", "/miss").await;
    }
    assert_eq!(
        status(&app, "10.0.0.3", "/hit").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // A *different* IP still has its own, untouched budget.
    assert_eq!(status(&app, "10.0.0.4", "/hit").await, StatusCode::OK);
}

#[tokio::test]
async fn a_cancelled_request_leaves_no_trace() {
    ensure_config();
    let app = test_router();
    // The client disconnects while the lookup is still running.
    for _ in 0..100 {
        let call = status(&app, "10.0.0.5", "/pending");
        assert!(
            tokio::time::timeout(Duration::from_millis(5), call)
                .await
                .is_err()
        );
    }
    // Nothing was counted or held: the whole miss budget is still there.
    for _ in 0..60 {
        assert_eq!(
            status(&app, "10.0.0.5", "/miss").await,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        status(&app, "10.0.0.5", "/miss").await,
        StatusCode::TOO_MANY_REQUESTS
    );
}
