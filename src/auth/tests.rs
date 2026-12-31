use super::*;
use axum::http::{HeaderMap, Request, request::Parts};
use std::net::SocketAddr;
use std::sync::{Arc, Once};

/// `Config` is a process-wide `OnceLock` — initialize it once for all
/// tests in this binary that need `Auth::hash_token`.
pub(crate) fn init_test_config() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let config = crate::config::Config::from_vars([
            ("BYTEBURROW__DATABASE_URL", "postgres://unused"),
            ("BYTEBURROW__SECRET_KEY", crate::config::TEST_SECRET_KEY),
        ])
        .expect("test config");
        crate::config::Config::set(Arc::new(config));
    });
}

#[test]
fn hash_token_is_deterministic() {
    init_test_config();
    assert_eq!(Auth::hash_token("hello"), Auth::hash_token("hello"));
}

#[test]
fn hash_token_differs_for_different_input() {
    init_test_config();
    assert_ne!(Auth::hash_token("hello"), Auth::hash_token("world"));
}

#[test]
fn hash_token_is_keyed_hmac_not_plain_sha256() {
    use sha2::Digest;
    init_test_config();
    let plain = hex::encode(sha2::Sha256::digest(b"password123"));
    assert_ne!(Auth::hash_token("password123"), plain);
    assert_ne!(Auth::hash_token("password123"), "password123");
}

#[test]
fn hash_password_produces_argon2id_phc_string() {
    let hash = Auth::hash_password_sync("hunter2").expect("hashing should succeed");
    assert!(hash.starts_with("$argon2id$"));
}

#[test]
fn hash_password_uses_a_fresh_salt_each_time() {
    let a = Auth::hash_password_sync("hunter2").expect("hashing should succeed");
    let b = Auth::hash_password_sync("hunter2").expect("hashing should succeed");
    assert_ne!(a, b);
}

async fn parts_for_uri(uri: &str) -> Parts {
    Request::builder().uri(uri).body(()).unwrap().into_parts().0
}

#[tokio::test]
async fn extract_token_from_bearer_header() {
    let mut parts = parts_for_uri("/anything").await;
    parts.headers.insert(
        axum::http::header::AUTHORIZATION,
        "Bearer my-bearer-token".parse().unwrap(),
    );

    assert_eq!(
        extract_token(&mut parts).await,
        Some("my-bearer-token".to_string())
    );
}

#[tokio::test]
async fn extract_token_ignores_query_param() {
    // Issue #36: `?token=` is a token-leakage vector (URLs are logged by
    // proxies, leak into Referer/history/bookmarks) and is no longer an
    // accepted transport. A query-borne token alone must yield `None`.
    let mut parts = parts_for_uri("/files?foo=bar&token=abc123&baz=qux").await;

    assert_eq!(extract_token(&mut parts).await, None);
}

#[tokio::test]
async fn extract_token_from_cookie() {
    let mut parts = parts_for_uri("/anything").await;
    parts.headers.insert(
        axum::http::header::COOKIE,
        "other=1; session_token=cookie-token; more=2"
            .parse()
            .unwrap(),
    );

    assert_eq!(
        extract_token(&mut parts).await,
        Some("cookie-token".to_string())
    );
}

#[tokio::test]
async fn extract_token_prefers_bearer_over_query_and_cookie() {
    // The query token must be ignored, not just deprioritized.
    let mut parts = parts_for_uri("/anything?token=query-token").await;
    parts.headers.insert(
        axum::http::header::AUTHORIZATION,
        "Bearer bearer-token".parse().unwrap(),
    );
    parts.headers.insert(
        axum::http::header::COOKIE,
        "session_token=cookie-token".parse().unwrap(),
    );

    assert_eq!(
        extract_token(&mut parts).await,
        Some("bearer-token".to_string())
    );
}

#[tokio::test]
async fn extract_token_falls_back_to_cookie_when_query_token_present() {
    // A query token alongside a cookie must not win (nor be used at all).
    let mut parts = parts_for_uri("/anything?token=query-token").await;
    parts.headers.insert(
        axum::http::header::COOKIE,
        "session_token=cookie-token".parse().unwrap(),
    );

    assert_eq!(
        extract_token(&mut parts).await,
        Some("cookie-token".to_string())
    );
}

#[tokio::test]
async fn extract_token_returns_none_when_absent() {
    let mut parts = parts_for_uri("/anything").await;

    assert_eq!(extract_token(&mut parts).await, None);
}

fn headers_with_forwarded_for(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", value.parse().unwrap());
    headers
}

fn peer_addr() -> SocketAddr {
    "203.0.113.7:12345".parse().unwrap()
}

#[test]
fn resolve_ip_ignores_spoofed_forwarded_header_when_untrusted() {
    let headers = headers_with_forwarded_for("6.6.6.6");

    // Untrusted by default: any client-supplied X-Forwarded-For must be
    // ignored in favor of the real TCP peer address.
    assert_eq!(
        resolve_ip_address(&headers, Some(peer_addr()), false),
        Some("203.0.113.7".to_string())
    );
}

#[test]
fn resolve_ip_uses_forwarded_header_when_trusted() {
    let headers = headers_with_forwarded_for("198.51.100.1, 10.0.0.1");

    assert_eq!(
        resolve_ip_address(&headers, Some(peer_addr()), true),
        Some("198.51.100.1".to_string())
    );
}

#[test]
fn resolve_ip_falls_back_to_peer_when_trusted_but_header_absent() {
    let headers = HeaderMap::new();

    assert_eq!(
        resolve_ip_address(&headers, Some(peer_addr()), true),
        Some("203.0.113.7".to_string())
    );
}

#[test]
fn resolve_ip_returns_none_when_no_peer_and_untrusted() {
    let headers = headers_with_forwarded_for("6.6.6.6");

    assert_eq!(resolve_ip_address(&headers, None, false), None);
}

/// On a current-thread runtime a task spawned before the hash can only run
/// while `hash_password` yields — i.e. while Argon2 runs elsewhere. Inline
/// hashing never yields, so the flag would still be unset when it returns.
#[tokio::test(flavor = "current_thread")]
async fn hash_password_off_runtime_verifies() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let ran = Arc::new(AtomicBool::new(false));
    let flag = ran.clone();
    tokio::spawn(async move { flag.store(true, Ordering::SeqCst) });
    let hash = Auth::hash_password("hunter2")
        .await
        .expect("hashing should succeed");
    assert!(
        ran.load(Ordering::SeqCst),
        "the runtime thread must stay free while Argon2 runs"
    );
    assert!(hash.starts_with("$argon2id$"));
    assert!(crate::auth::basic::verify_password("hunter2", &hash));
}
