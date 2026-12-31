//! Lightweight, process-local rate limiting (M1 + H16).
//!
//! Two brute-force surfaces are throttled by client IP:
//!
//! - **Login** (`POST /api/user/login`): credential stuffing. Default 10
//!   attempts / 60 s / IP.
//! - **Share-token lookups** (`/api/share/…` with `X-Share-Token`, public
//!   links `/s/{token}/…`; ADR 0016): only failed lookups (unknown or expired
//!   token) count, 60 / 60 s / IP; valid-link requests never count toward
//!   the limit (an IP over its miss budget is refused on valid links too;
//!   [`share_token_lookup`]).
//!
//! # Implementation
//!
//! A fixed-window counter per `(ip, window-start)` pair is the simplest scheme
//! that needs no clock arithmetic on each request beyond a floor division.
//! Each `check` records the window start and request count; when the window
//! advances the counter resets. Expired windows are pruned opportunistically on
//! every check so the table can never grow unbounded from idle clients.
//!
//! The state lives in a `std::sync::Mutex<HashMap>` rather than a tokio mutex:
//! the critical section is a HashMap lookup plus a couple of integer ops, never
//! awaiting, so a sync mutex avoids the async overhead and is held for
//! microseconds at most.
//!
//! # Scope / trade-offs
//!
//! This is process-local, exactly like the WebDAV [`LockManager`](crate::web::dav)
//! and the session store. ByteBurrow is a single-node personal-cloud app, so a
//! per-process limiter is sufficient; a multi-node deployment would need a
//! shared store (Redis et al.), which is explicitly out of scope here. The
//! limiter is also best-effort: it protects the common case of a single client
//! hammering the API, not a determined distributed attacker.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The per-key state of one fixed window.
#[derive(Debug, Clone, Copy)]
struct WindowState {
    /// Start instant of the current window.
    window_start: Instant,
    /// Requests counted so far within that window.
    count: u32,
}

/// A fixed-window rate limiter keyed by an arbitrary string (typically a
/// client IP).
///
/// See the [module docs](self) for the design rationale and scope limits.
pub struct RateLimiter {
    inner: Mutex<HashMap<String, WindowState>>,
    max_requests: u32,
    window: Duration,
}

impl RateLimiter {
    /// Construct a limiter that allows `max_requests` per rolling `window`.
    pub fn new(max_requests: u32, window: Duration) -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            max_requests,
            window,
        }
    }

    /// Record an attempt for `key`: `true` if it is allowed, `false` if it
    /// must be rejected with 429. The attempt is counted even then, so a
    /// flood keeps the window "hot" until it elapses. Expired windows are
    /// pruned on every call.
    pub fn check(&self, key: &str) -> bool {
        let now = Instant::now();
        let window = self.window;

        let mut map = match self.inner.lock() {
            Ok(guard) => guard,
            // A poisoned mutex means a previous caller panicked mid-check; we'd
            // rather fail open (allow the request) than wedge the endpoint.
            Err(guard) => {
                prune(&mut guard.into_inner(), now, window);
                return true;
            }
        };

        // Opportunistic GC: drop windows that have fully elapsed so idle keys
        // don't accumulate. Runs on every check, so the cost stays amortized.
        prune(&mut map, now, window);

        let state = map.entry(key.to_owned()).or_insert(WindowState {
            window_start: now,
            count: 0,
        });

        // If the previous window has rolled over, start a fresh count.
        if now.duration_since(state.window_start) >= window {
            state.window_start = now;
            state.count = 0;
        }

        state.count += 1;
        state.count <= self.max_requests
    }

    /// Whether `key` has already reached its limit in the current window,
    /// without counting an attempt. Pairs with [`check`](Self::check) used as
    /// "record one" when only *failures* should count (ADR 0013): peek before
    /// the expensive work, record only when it fails.
    pub fn is_limited(&self, key: &str) -> bool {
        let map = match self.inner.lock() {
            Ok(guard) => guard,
            Err(guard) => guard.into_inner(),
        };
        map.get(key).is_some_and(|state| {
            Instant::now().duration_since(state.window_start) < self.window
                && state.count >= self.max_requests
        })
    }

    /// The window length this limiter was configured with. Used to populate the
    /// `Retry-After` header on 429 responses.
    pub fn window(&self) -> Duration {
        self.window
    }
}

/// Drop every entry whose window has fully elapsed relative to `now`.
fn prune(map: &mut HashMap<String, WindowState>, now: Instant, window: Duration) {
    map.retain(|_, state| now.duration_since(state.window_start) < window);
}

// ---------------------------------------------------------------------------
// Global instances — one limiter per protected surface.
// ---------------------------------------------------------------------------

/// 10 login attempts per 60 s per IP.
const LOGIN_MAX: u32 = 10;
/// 60 failed share-token lookups per 60 s per IP.
const SHARE_MAX: u32 = 60;
const WINDOW: Duration = Duration::from_secs(60);

/// 10 failed password verifications per 60 s, per client IP and per
/// username (Basic auth + login).
const AUTH_FAILURE_MAX: u32 = 10;

static LOGIN: OnceLock<RateLimiter> = OnceLock::new();
static AUTH_FAILURE: OnceLock<RateLimiter> = OnceLock::new();
static SHARE: OnceLock<RateLimiter> = OnceLock::new();

/// The login brute-force limiter.
pub fn login_limiter() -> &'static RateLimiter {
    LOGIN.get_or_init(|| RateLimiter::new(LOGIN_MAX, WINDOW))
}

/// The failed-password limiter (ADR 0013). Keys are `ip:<addr>` and
/// `user:<name>`; only failed verifications are recorded.
pub fn auth_failure_limiter() -> &'static RateLimiter {
    AUTH_FAILURE.get_or_init(|| RateLimiter::new(AUTH_FAILURE_MAX, WINDOW))
}

/// The share-token enumeration limiter; only failed lookups count.
pub fn share_limiter() -> &'static RateLimiter {
    SHARE.get_or_init(|| RateLimiter::new(SHARE_MAX, WINDOW))
}

// ---------------------------------------------------------------------------
// Share-token lookup throttle (H16)
// ---------------------------------------------------------------------------

/// Resolve the client IP from a request, using the same rules as the login
/// handler: honor `X-Forwarded-For`/`X-Real-IP` only when
/// `trust_forwarded_headers` is set, otherwise fall back to the TCP peer from
/// `ConnectInfo`. Returns `"unknown"` if neither is available so the request is
/// still bucketed (and thus throttled) rather than bypassed.
fn client_ip(
    headers: &axum::http::HeaderMap,
    connect_info: Option<std::net::SocketAddr>,
) -> String {
    let trust = crate::config::Config::get().trust_forwarded_headers;
    crate::auth::resolve_ip_address(headers, connect_info, trust)
        .unwrap_or_else(|| "unknown".to_string())
}

/// Look a share token up (`lookup`) for the client at `headers` /
/// `connect_info`, throttling token guessing per IP (H16). Only the lookup is
/// limited, never the handler that follows it:
///
/// - an IP already over its miss budget gets 429 before the lookup runs;
/// - a miss (404 unknown, 410 expired — not a database error, which is the
///   server's fault) is recorded synchronously before it is returned;
/// - a hit records and holds nothing, so requests of Kodi, `wget -r` or a
///   seeking video player over a valid link never count toward the limit,
///   however many it has in flight (an IP over its miss budget is refused
///   on valid links too), and a cancelled request leaves no trace.
///
/// Concurrent misses from one IP may all pass the budget check before the
/// first is recorded. That is accepted: a token has 122 random bits, so the
/// limit bounds database load from guessing, not the odds of a guess.
pub async fn share_token_lookup<T>(
    headers: &axum::http::HeaderMap,
    connect_info: Option<std::net::SocketAddr>,
    lookup: impl Future<Output = Result<T, crate::web::ApiError>>,
) -> Result<T, axum::response::Response> {
    limit_misses(share_limiter(), &client_ip(headers, connect_info), lookup).await
}

/// [`share_token_lookup`] against any limiter and key.
async fn limit_misses<T>(
    limiter: &RateLimiter,
    key: &str,
    lookup: impl Future<Output = Result<T, crate::web::ApiError>>,
) -> Result<T, axum::response::Response> {
    use axum::http::{StatusCode, header};
    use axum::response::IntoResponse;

    if limiter.is_limited(key) {
        let retry_after = header::HeaderValue::from(limiter.window().as_secs());
        let body = axum::Json(crate::web::ErrorResponse {
            error: "Too many requests".to_string(),
        });
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, retry_after)],
            body,
        )
            .into_response());
    }
    lookup.await.map_err(|e| {
        let response = e.into_response();
        if matches!(response.status(), StatusCode::NOT_FOUND | StatusCode::GONE) {
            limiter.check(key);
        }
        response
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_requests_under_the_limit() {
        let limiter = RateLimiter::new(3, Duration::from_secs(60));
        // The first three attempts within the window all pass.
        assert!(limiter.check("1.2.3.4"));
        assert!(limiter.check("1.2.3.4"));
        assert!(limiter.check("1.2.3.4"));
    }

    #[test]
    fn blocks_requests_over_the_limit() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        assert!(limiter.check("client"));
        assert!(limiter.check("client"));
        // The third is over the limit and is refused.
        assert!(!limiter.check("client"));
        // Further attempts stay refused until the window rolls over.
        assert!(!limiter.check("client"));
    }

    #[test]
    fn counts_per_key_independently() {
        let limiter = RateLimiter::new(1, Duration::from_secs(60));
        assert!(limiter.check("a"));
        // 'b' has its own budget — unaffected by 'a' hitting its limit.
        assert!(limiter.check("b"));
        assert!(!limiter.check("b"));
        // 'a' is still at its own limit.
        assert!(!limiter.check("a"));
    }

    #[test]
    fn window_reset_allows_again() {
        // A zero-duration window means every check lands in a fresh window, so
        // the limiter never blocks — exercising the rollover path without a
        // real sleep.
        let limiter = RateLimiter::new(1, Duration::from_millis(0));
        assert!(limiter.check("k"));
        // With a zero-length window the previous window is always "elapsed",
        // so the count resets and the request is allowed again.
        assert!(limiter.check("k"));
    }

    #[test]
    fn over_limit_stays_hot_within_window() {
        // An over-limit request still counts, keeping the window hot so a flood
        // cannot "spend" the budget and then immediately succeed.
        let limiter = RateLimiter::new(1, Duration::from_secs(60));
        assert!(limiter.check("k"));
        for _ in 0..10 {
            assert!(!limiter.check("k"));
        }
    }

    #[test]
    fn pruning_drops_expired_entries() {
        let limiter = RateLimiter::new(1, Duration::from_millis(0));
        limiter.check("idle");
        // A zero-length window means the "idle" entry is already expired on the
        // next check; run a check for a different key and confirm the expired
        // entry is pruned (the map shrinks back toward only live keys).
        limiter.check("other");
        let map = limiter.inner.lock().unwrap();
        // "idle" must have been pruned; at most the just-touched "other" remains.
        assert!(
            !map.contains_key("idle"),
            "expired entry should have been pruned"
        );
    }

    #[test]
    fn is_limited_peeks_without_counting() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        assert!(!limiter.is_limited("k"));
        assert!(!limiter.is_limited("k"), "peeking must not count");
        limiter.check("k");
        assert!(!limiter.is_limited("k"));
        limiter.check("k");
        assert!(limiter.is_limited("k"));
        assert!(!limiter.is_limited("other"));
    }

    #[test]
    fn is_limited_resets_after_window() {
        let limiter = RateLimiter::new(1, Duration::from_millis(0));
        limiter.check("k");
        assert!(!limiter.is_limited("k"));
    }

    fn miss() -> Result<(), crate::web::ApiError> {
        Err(crate::web::not_found_msg("Share not found"))
    }

    #[tokio::test]
    async fn only_unknown_or_expired_tokens_count_as_misses() {
        use crate::web::ApiError;
        let limiter = RateLimiter::new(1, Duration::from_secs(60));
        let db_down = || ApiError::Db(sea_orm::DbErr::Custom("down".into()));
        for _ in 0..3 {
            let r = limit_misses(&limiter, "k", async { Ok::<_, ApiError>(()) }).await;
            assert!(r.is_ok(), "a hit records nothing");
            let r = limit_misses(&limiter, "k", async { Err::<(), _>(db_down()) }).await;
            assert_eq!(r.unwrap_err().status(), 500, "a DB error is no miss");
        }
        assert!(!limiter.is_limited("k"));
        let gone = limit_misses(&limiter, "k", async {
            Err::<(), _>(ApiError::Gone { msg: "x".into() })
        });
        assert_eq!(gone.await.unwrap_err().status(), 410);
        // Over the budget: 429 before the lookup runs, for a valid token too.
        let r = limit_misses(&limiter, "k", async { Ok::<_, ApiError>(()) }).await;
        assert_eq!(r.unwrap_err().status(), 429);
        assert_eq!(
            limit_misses(&limiter, "other", async { miss() })
                .await
                .unwrap_err()
                .status(),
            404
        );
    }

    #[tokio::test]
    async fn a_cancelled_lookup_leaves_no_trace() {
        let limiter = RateLimiter::new(1, Duration::from_secs(60));
        let pending = limit_misses(&limiter, "k", std::future::pending::<Result<(), _>>());
        let cancelled = tokio::time::timeout(Duration::from_millis(10), pending).await;
        assert!(cancelled.is_err(), "still looking up when dropped");
        assert!(limiter.inner.lock().unwrap().is_empty());
        assert_eq!(
            limit_misses(&limiter, "k", async { miss() })
                .await
                .unwrap_err()
                .status(),
            404
        );
    }

    #[test]
    fn window_accessor_returns_configured_duration() {
        let limiter = RateLimiter::new(5, Duration::from_secs(42));
        assert_eq!(limiter.window(), Duration::from_secs(42));
    }

    #[test]
    fn global_limiters_are_singletons() {
        // Same address on every call — `get_or_init` returns the one instance.
        assert!(std::ptr::eq(login_limiter(), login_limiter()));
        assert!(std::ptr::eq(share_limiter(), share_limiter()));
        // And the two are distinct instances.
        assert!(!std::ptr::eq(login_limiter(), share_limiter()));
    }
}
