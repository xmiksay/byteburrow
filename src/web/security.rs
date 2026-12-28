//! Request/response security layers: the stateless CSRF guard, the security
//! response headers (CSP, HSTS, …) and the CORS layer.

use super::{ErrorResponse, scope};
use crate::config::Config;
use axum::{
    Json,
    http::{HeaderValue, Method, StatusCode, header},
    response::IntoResponse,
};

// ---------------------------------------------------------------------------
// Stateless CSRF defense (C5)
// ---------------------------------------------------------------------------
//
// `SameSite=Strict` + `HttpOnly` cookies mitigate CSRF at the browser level,
// but if an operator ever opens `CORS_ALLOWED_ORIGINS` broadly (the CORS layer
// uses `allow_credentials(true)`), credentialed cross-origin mutation becomes
// possible. This is a server-side, stateless, OWASP-recommended backstop using
// the `Sec-Fetch-Site` header (primary) with an `Origin` fallback. No tokens,
// no storage, no frontend changes.
//
// Only unsafe methods (POST/PUT/DELETE/PATCH) are checked; safe methods and
// OPTIONS preflight always pass through.

/// An HTTP method that mutates server state and therefore requires a CSRF
/// check. GET/HEAD/OPTIONS/TRACE are never checked.
fn is_unsafe_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::DELETE | Method::PATCH
    )
}

/// Derive the server's own origin (scheme + host + port, no path) from
/// `base_url`. Returns the trimmed origin string, or the raw `base_url` if it
/// has no path component to strip (the common case where `base_url` is already
/// just an origin like `http://localhost:3000`).
fn origin_from_base_url(base_url: &str) -> String {
    // base_url is `http(s)://host[:port]` — almost always already origin-only.
    // Strip a trailing path/query if one is present.
    let after_scheme = base_url.split("://").nth(1).unwrap_or(base_url);
    let scheme_prefix_len = base_url.len() - after_scheme.len();
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    base_url[..scheme_prefix_len + authority.len()].to_owned()
}

/// The pure decision core of the CSRF guard. Extracted so it can be unit-tested
/// in isolation without spinning up a server.
///
/// Inputs:
/// - `method`: the HTTP method.
/// - `sec_fetch_site`: the value of the `Sec-Fetch-Site` request header, if
///   the client sent one.
/// - `origin`: the value of the `Origin` request header, if present.
/// - `own_origin`: the server's own origin derived from `base_url`.
/// - `allowed_origins`: the trusted cross-origin allowlist (from
///   `cors_allowed_origins`), as an iterator of trimmed origin strings.
///
/// Returns `true` to allow, `false` to reject with 403.
fn csrf_decision<'a, I>(
    method: &Method,
    sec_fetch_site: Option<&str>,
    origin: Option<&str>,
    own_origin: &str,
    allowed_origins: I,
) -> bool
where
    I: IntoIterator<Item = &'a str>,
{
    // Safe methods are never checked.
    if !is_unsafe_method(method) {
        return true;
    }

    // 1. Sec-Fetch-Site is the primary signal (modern browsers send it on all
    //    fetches). It is unspoofable from a cross-origin context.
    if let Some(site) = sec_fetch_site {
        return matches!(site, "same-origin" | "same-site" | "none");
    }

    // 2. No Sec-Fetch-Site → either a non-browser client (curl, desktop DAV
    //    app) or an older browser. Fall back to Origin.
    let Some(origin) = origin else {
        // No Origin header at all → legitimate non-browser API client. Allow.
        return true;
    };

    // Origin present: allow if it is our own origin or explicitly trusted.
    origin == own_origin || allowed_origins.into_iter().any(|o| o == origin)
}

/// The `Origin`/`Sec-Fetch-Site` headers are case-insensitive names but we read
/// them once here to avoid repeating the lookup. [`HeaderMap::get`] returns the
/// first value; both headers are single-valued in practice.
fn read_csrf_headers(headers: &axum::http::HeaderMap) -> (Option<String>, Option<String>) {
    let sec_fetch_site = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    (sec_fetch_site, origin)
}

/// Axum middleware: stateless CSRF guard for unsafe methods.
///
/// See [`csrf_decision`] for the decision logic. Reads config from the global
/// `Config` singleton (the server sets it before serving).
pub(super) async fn csrf_guard(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let method = request.method().clone();

    if !is_unsafe_method(&method) {
        return next.run(request).await;
    }

    let (sec_fetch_site, origin) = read_csrf_headers(request.headers());
    let config = Config::get();
    let own_origin = origin_from_base_url(&config.base_url);
    let allowed: Vec<&str> = config
        .cors_allowed_origins
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let allowed_decision = csrf_decision(
        &method,
        sec_fetch_site.as_deref(),
        origin.as_deref(),
        &own_origin,
        allowed.iter().copied(),
    );

    if allowed_decision {
        next.run(request).await
    } else {
        (
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "Cross-site request blocked".to_string(),
            }),
        )
            .into_response()
    }
}

// ---------------------------------------------------------------------------
// Security response headers (M2) + HSTS
// ---------------------------------------------------------------------------
//
// A single `from_fn` middleware stamps a baseline set of browser security
// headers on *every* response (200s, 4xx from CSRF/CORS, 5xx errors). Being
// the outermost layer, it runs after TraceLayer/CORS/CSRF and decorates even
// short-circuited responses. The heavy lifting is split into pure helpers so
// the HSTS conditional and the exact directive strings are unit-testable
// without a server.
//
// `Referrer-Policy: no-referrer` doubles as the H16 fix: share tokens ride in
// the URL path (`/s/<token>`), and `no-referrer` guarantees no `Referer` header
// leaks them to any third-party origin the rendered page might contact.

/// `Strict-Transport-Security` value, sent only over HTTPS deployments.
///
/// HSTS is a *positive* instruction: a browser that sees it over plain HTTP
/// would simply ignore it, but a man-in-the-middle on the first HTTP hop could
/// strip it. We therefore only emit it when the operator has explicitly told us
/// the service is fronted by HTTPS (`base_url` starts with `https://`), so we
/// never imply a guarantee the deployment can't back up.
fn hsts_header(base_url: &str) -> Option<&'static str> {
    base_url
        .starts_with("https://")
        .then_some("max-age=31536000; includeSubDomains")
}

/// Strict Content-Security-Policy.
///
/// `frontend/dist/index.html` references only an external `type="module"`
/// script under `/assets/` — no inline `<script>`, no inline event handlers —
/// so `script-src 'self'` is safe *without* `'unsafe-inline'`. This is
/// defense-in-depth: even if the C2 DOMPurify escape hatch let markup through,
/// or a `/dav/` directory listing rendered an attacker-controlled filename,
/// inline `<script>`/`on*=` are blocked at the browser.
fn csp_header() -> &'static str {
    "default-src 'self'; \
     script-src 'self'; \
     style-src 'self' 'unsafe-inline'; \
     img-src 'self' data: blob:; \
     font-src 'self'; \
     connect-src 'self'; \
     object-src 'none'; \
     base-uri 'self'; \
     form-action 'self'"
}

/// Pure decision core for the security-headers middleware: returns the value
/// to set (or `None` to leave the header unset) for a given header name.
/// Extracted so the per-header policy — including the HSTS conditional — is
/// unit-testable in isolation.
fn security_header_value(name: &header::HeaderName, base_url: &str) -> Option<&'static str> {
    match *name {
        header::X_CONTENT_TYPE_OPTIONS => Some("nosniff"),
        header::X_FRAME_OPTIONS => Some("DENY"),
        header::REFERRER_POLICY => Some("no-referrer"),
        header::CONTENT_SECURITY_POLICY => Some(csp_header()),
        // HSTS is conditional on the deployment scheme — see `hsts_header`.
        _ if *name == header::STRICT_TRANSPORT_SECURITY => hsts_header(base_url),
        _ => None,
    }
}

/// Stamp the security-headers baseline onto a response. Inlined into the
/// middleware below; kept as a function so the header set + HSTS conditional
/// is exercised by unit tests without standing up an HTTP server.
fn apply_security_headers(
    mut response: axum::response::Response,
    base_url: &str,
) -> axum::response::Response {
    let headers = response.headers_mut();
    for name in [
        header::X_CONTENT_TYPE_OPTIONS,
        header::X_FRAME_OPTIONS,
        header::REFERRER_POLICY,
        header::CONTENT_SECURITY_POLICY,
        header::STRICT_TRANSPORT_SECURITY,
    ] {
        let Some(value) = security_header_value(&name, base_url) else {
            continue;
        };
        // `insert` overwrites any prior value so we always own the security
        // posture. A CSP is appended instead: every policy is enforced, so an
        // inner one (the read API's `sandbox`) can only tighten the baseline.
        if name == header::CONTENT_SECURITY_POLICY {
            headers.append(name, HeaderValue::from_static(value));
        } else {
            headers.insert(name, HeaderValue::from_static(value));
        }
    }
    response
}

/// `from_fn` middleware: applies the security-headers baseline to every
/// response, including errors short-circuited by inner layers (CSRF, CORS).
pub async fn security_headers(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    // `base_url` is the only config field the header policy consults; reading
    // it here keeps the middleware stateless (no clone into AppState).
    let base_url = Config::get().base_url.clone();
    let response = next.run(request).await;
    apply_security_headers(response, &base_url)
}

/// Build the CORS layer from `cors_allowed_origins`. Same-origin requests are
/// never subject to CORS at all, so an empty allowlist (the default) simply
/// means no *cross*-origin caller is granted access — it does not affect the
/// app's own frontend or the Vite dev proxy (which forwards server-to-server,
/// outside the browser's CORS enforcement).
pub(super) fn build_cors_layer(config: &Config) -> tower_http::cors::CorsLayer {
    use axum::http::{HeaderValue, Method};
    use tower_http::cors::{AllowOrigin, CorsLayer};

    let origins: Vec<HeaderValue> = config
        .cors_allowed_origins
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();

    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::HeaderName::from_static(scope::SHARE_TOKEN_HEADER),
        ])
        .allow_credentials(true)
}

#[cfg(test)]
mod tests;
