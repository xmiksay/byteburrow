//! Integration tests for the H16 share-lookup rate limiter middleware.
//!
//! Mounts the real `share_rate_limit` middleware over trivial handlers and
//! drives it with `oneshot` requests, proving the middleware:
//!  - counts only failed token lookups (responses marked `ShareTokenMiss`),
//!    so heavy traffic over a valid link is never throttled,
//!  - starts returning 429 once the per-IP budget of misses is exhausted,
//!  - stamps a `Retry-After` header on the 429, and
//!  - keys independently by client IP, and
//!  - counts an attempt before the handler runs, so concurrent misses cannot
//!    all pass before the first one is recorded.
//!
//! No database is required: `/hit` stands for a resolved token, `/miss` for an
//! unknown one. Because the
//! limiter is a process-global `OnceLock`, these tests use a throwaway `ip` per
//! run to avoid cross-test interference with whatever quota state earlier tests
//! in the binary may have left behind.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::middleware::from_fn;
use axum::response::IntoResponse;
use axum::routing::get;
use byteburrow::config::Config;
use byteburrow::web::rate_limit::{ShareTokenMiss, share_rate_limit};
use std::sync::{Arc, Once};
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

/// The share rate-limit middleware over a handler that resolved its token
/// (`/hit`) and one that did not (`/miss`, marked like `rate_limit::token_miss`).
fn test_router() -> Router {
    Router::new()
        .route("/hit", get(|| async { "ok" }))
        .route(
            "/miss",
            get(|| async {
                let mut res = StatusCode::NOT_FOUND.into_response();
                res.extensions_mut().insert(ShareTokenMiss);
                res
            }),
        )
        .route(
            "/slow-miss",
            get(|| async {
                // Still looking the token up while the others arrive.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                let mut res = StatusCode::NOT_FOUND.into_response();
                res.extensions_mut().insert(ShareTokenMiss);
                res
            }),
        )
        .layer(from_fn(share_rate_limit))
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

#[tokio::test]
async fn resolved_tokens_are_never_throttled() {
    ensure_config();
    let app = test_router();
    // Far over the budget: a video player seeking, `wget -r` over a folder.
    for _ in 0..200 {
        let resp = app
            .clone()
            .oneshot(request_from("10.0.0.1", "/hit"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn over_limit_misses_return_429_with_retry_after() {
    ensure_config();
    let app = test_router();

    // The first SHARE_MAX (60) misses pass through; then every request from
    // that IP — even one for a valid token — is throttled with 429.
    for _ in 0..60 {
        let resp = app
            .clone()
            .oneshot(request_from("10.0.0.2", "/miss"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "under the limit");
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
        let _ = app
            .clone()
            .oneshot(request_from("10.0.0.3", "/miss"))
            .await
            .unwrap();
    }
    let blocked = app
        .clone()
        .oneshot(request_from("10.0.0.3", "/hit"))
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);

    // A *different* IP still has its own, untouched budget.
    let other = app.oneshot(request_from("10.0.0.4", "/hit")).await.unwrap();
    assert_eq!(other.status(), StatusCode::OK);
}

#[tokio::test]
async fn concurrent_misses_cannot_exceed_the_budget() {
    ensure_config();
    let app = test_router();
    // 70 lookups in flight at once: the first 60 are admitted, the rest are
    // refused before any of the admitted ones has finished.
    let calls = (0..70).map(|_| {
        let app = app.clone();
        async move {
            app.oneshot(request_from("10.0.0.5", "/slow-miss"))
                .await
                .unwrap()
                .status()
        }
    });
    let statuses = futures_util::future::join_all(calls).await;
    let refused = statuses
        .iter()
        .filter(|s| **s == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert_eq!(refused, 10, "{statuses:?}");
}
