use super::*;

#[test]
fn origin_from_base_url_strips_path() {
    // The common case: base_url is already just an origin.
    assert_eq!(
        origin_from_base_url("http://localhost:3000"),
        "http://localhost:3000"
    );
    // A trailing path/query is stripped down to the origin.
    assert_eq!(
        origin_from_base_url("https://cloud.example.com/"),
        "https://cloud.example.com"
    );
    assert_eq!(
        origin_from_base_url("https://cloud.example.com/some/path?x=1"),
        "https://cloud.example.com"
    );
    // Default scheme + no port.
    assert_eq!(
        origin_from_base_url("https://example.com"),
        "https://example.com"
    );
}

#[test]
fn csrf_safe_methods_always_allowed() {
    // GET/HEAD/OPTIONS bypass the guard regardless of headers.
    let own = "http://localhost:3000";
    for m in [Method::GET, Method::HEAD, Method::OPTIONS] {
        assert!(
            csrf_decision(
                &m,
                Some("cross-site"),
                Some("https://evil.example"),
                own,
                std::iter::empty(),
            ),
            "{m:?} should bypass the CSRF guard"
        );
    }
}

#[test]
fn csrf_sec_fetch_site_allows_same_origin_same_site_none() {
    let own = "http://localhost:3000";
    for ok in ["same-origin", "same-site", "none"] {
        assert!(
            csrf_decision(
                &Method::POST,
                Some(ok),
                Some("https://evil.example"),
                own,
                std::iter::empty(),
            ),
            "Sec-Fetch-Site={ok} on an unsafe method should be allowed"
        );
    }
}

#[test]
fn csrf_sec_fetch_site_rejects_cross_site() {
    assert!(!csrf_decision(
        &Method::POST,
        Some("cross-site"),
        None,
        "http://localhost:3000",
        std::iter::empty(),
    ));
    // Applies to every unsafe method.
    for m in [Method::PUT, Method::DELETE, Method::PATCH] {
        assert!(
            !csrf_decision(
                &m,
                Some("cross-site"),
                None,
                "http://localhost:3000",
                std::iter::empty(),
            ),
            "{m:?} with Sec-Fetch-Site=cross-site should be blocked"
        );
    }
}

#[test]
fn csrf_no_headers_means_non_browser_client_allowed() {
    // curl / a desktop DAV client sends neither header → allow.
    assert!(csrf_decision(
        &Method::POST,
        None,
        None,
        "http://localhost:3000",
        std::iter::empty(),
    ));
    assert!(csrf_decision(
        &Method::DELETE,
        None,
        None,
        "http://localhost:3000",
        std::iter::empty(),
    ));
}

#[test]
fn csrf_origin_fallback_allows_own_origin() {
    let own = "http://localhost:3000";
    assert!(csrf_decision(
        &Method::POST,
        None, // no Sec-Fetch-Site (older browser)
        Some(own),
        own,
        std::iter::empty(),
    ));
}

#[test]
fn csrf_origin_fallback_allows_trusted_cors_origin() {
    let own = "http://localhost:3000";
    let allowed = ["http://localhost:5173", "https://app.example.com"];
    assert!(csrf_decision(
        &Method::PUT,
        None,
        Some("http://localhost:5173"),
        own,
        allowed.iter().copied(),
    ));
    assert!(csrf_decision(
        &Method::DELETE,
        None,
        Some("https://app.example.com"),
        own,
        allowed.iter().copied(),
    ));
}

#[test]
fn csrf_origin_fallback_rejects_untrusted_origin() {
    let own = "http://localhost:3000";
    let allowed = ["http://localhost:5173"];
    assert!(!csrf_decision(
        &Method::POST,
        None,
        Some("https://evil.example"),
        own,
        allowed.iter().copied(),
    ));
    // An Origin that looks like our host but on a different scheme/port is
    // not trusted (https vs http, 3000 vs 3001).
    assert!(!csrf_decision(
        &Method::POST,
        None,
        Some("https://localhost:3000"),
        own,
        allowed.iter().copied(),
    ));
    assert!(!csrf_decision(
        &Method::POST,
        None,
        Some("http://localhost:3001"),
        own,
        allowed.iter().copied(),
    ));
}

#[test]
fn csrf_sec_fetch_site_takes_precedence_over_origin() {
    // Sec-Fetch-Site=cross-site must block even if Origin happens to match.
    assert!(!csrf_decision(
        &Method::POST,
        Some("cross-site"),
        Some("http://localhost:3000"),
        "http://localhost:3000",
        std::iter::empty(),
    ));
}

#[test]
fn csrf_empty_allowed_origins_blocks_all_cross_origin() {
    // Default config: no CORS allowlist → only same-origin is trusted.
    let own = "http://localhost:3000";
    assert!(!csrf_decision(
        &Method::POST,
        None,
        Some("http://localhost:5173"),
        own,
        // empty iterator — simulates default empty cors_allowed_origins
        "".split(',').filter(|s| !s.is_empty()),
    ));
}

// --- Security response headers (M2) -----------------------------------

#[test]
fn hsts_only_when_base_url_is_https() {
    // HTTPS deployment → HSTS is advertised.
    assert_eq!(
        hsts_header("https://cloud.example.com"),
        Some("max-age=31536000; includeSubDomains")
    );
    // Plain-HTTP deployment → never emit HSTS (a browser would ignore it,
    // but more importantly an MITM on the first hop could strip it).
    assert_eq!(hsts_header("http://localhost:3000"), None);
    // A string that merely contains "https" but isn't an https:// URL must
    // not trigger HSTS.
    assert_eq!(hsts_header("ftp://example.com/https"), None);
}

#[test]
fn security_headers_unconditional_set() {
    // These headers apply regardless of deployment scheme.
    assert_eq!(
        security_header_value(&header::X_CONTENT_TYPE_OPTIONS, "http://localhost:3000"),
        Some("nosniff")
    );
    assert_eq!(
        security_header_value(&header::X_FRAME_OPTIONS, "http://localhost:3000"),
        Some("DENY")
    );
    assert_eq!(
        security_header_value(&header::REFERRER_POLICY, "http://localhost:3000"),
        Some("no-referrer")
    );
}

#[test]
fn security_headers_csp_is_strict_no_unsafe_inline_script() {
    let csp = security_header_value(&header::CONTENT_SECURITY_POLICY, "http://localhost:3000")
        .expect("CSP always set");
    // The Vue build ships only an external type=module script (verified in
    // frontend/dist/index.html), so script-src must be 'self' only.
    assert!(csp.contains("script-src 'self'"));
    assert!(
        !csp.contains("script-src 'self' 'unsafe-inline'"),
        "script-src must NOT include 'unsafe-inline'"
    );
    // Defense-in-depth directives that neutralize reflected/stored XSS
    // even if sanitization (C2 DOMPurify) is bypassed.
    assert!(csp.contains("object-src 'none'"));
    assert!(csp.contains("base-uri 'self'"));
    assert!(csp.contains("form-action 'self'"));
}

#[test]
fn security_headers_hsts_via_helper() {
    // HSTS rides on the same dispatch as the unconditional headers.
    assert_eq!(
        security_header_value(&header::STRICT_TRANSPORT_SECURITY, "https://x"),
        Some("max-age=31536000; includeSubDomains")
    );
    assert_eq!(
        security_header_value(&header::STRICT_TRANSPORT_SECURITY, "http://x"),
        None
    );
}

#[test]
fn security_headers_unknown_header_returns_none() {
    assert_eq!(security_header_value(&header::ACCEPT, "https://x"), None);
}

#[test]
fn apply_security_headers_overwrites_inner_values() {
    // A handler may have set its own (weaker) value; the middleware owns
    // the posture and must overwrite rather than append (except CSP).
    let mut resp = (StatusCode::OK, "ok").into_response();
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("weak"),
    );
    resp.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox"),
    );
    let resp = apply_security_headers(resp, "http://localhost:3000");
    assert_eq!(
        resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    // An inner CSP is kept: the baseline is appended, both enforced.
    let csp = resp.headers().get_all(header::CONTENT_SECURITY_POLICY);
    assert_eq!(csp.iter().count(), 2);
    assert_eq!(csp.iter().next().unwrap(), "sandbox");
    // HSTS absent under http, present under https.
    assert!(
        resp.headers()
            .get(header::STRICT_TRANSPORT_SECURITY)
            .is_none()
    );
}

#[test]
fn apply_security_headers_all_present_on_https() {
    let resp = (StatusCode::OK, "ok").into_response();
    let resp = apply_security_headers(resp, "https://cloud.example.com");
    let h = resp.headers();
    assert_eq!(h.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(h.get(header::X_FRAME_OPTIONS).unwrap(), "DENY");
    assert_eq!(h.get(header::REFERRER_POLICY).unwrap(), "no-referrer");
    assert!(
        h.get(header::CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("script-src 'self'")
    );
    assert_eq!(
        h.get(header::STRICT_TRANSPORT_SECURITY).unwrap(),
        "max-age=31536000; includeSubDomains"
    );
}
