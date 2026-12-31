//! Per-request ids and the HTTP trace span.
//!
//! Every request gets an `x-request-id` (a fresh UUID unless the client or a
//! reverse proxy already sent a well-formed one — 1–64 characters of
//! `[A-Za-z0-9._-]`; anything else is dropped and replaced, never a 400, so a
//! client cannot inject arbitrary text into the logs), echoed on the response
//! and recorded on the
//! request's tracing span. Errors logged while handling the request — e.g. the
//! detail behind a generic 500 body ([`crate::web::INTERNAL_BODY`]) — therefore
//! carry the same id the client sees, so a report can be matched to the log.
//! A public share token in the path (`/s/{token}/…`) is logged as is: it
//! identifies the share, it is not a secret (ADR 0016).

use axum::{
    Router,
    http::{HeaderName, HeaderValue, Request},
};
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

pub const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// Wrap `router` in the trace layer plus request-id assignment and
/// propagation. Layer order matters: a malformed client id is dropped
/// outermost, then the id is set, so the trace span created inside both can
/// read the header.
pub fn apply<S>(router: Router<S>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router
        .layer(TraceLayer::new_for_http().make_span_with(make_span))
        .layer(PropagateRequestIdLayer::new(X_REQUEST_ID))
        .layer(SetRequestIdLayer::new(X_REQUEST_ID, MakeRequestUuid))
        .layer(axum::middleware::map_request(drop_malformed_request_id))
}

/// Keep the client's first `x-request-id` only when it is well formed; any
/// further copies go too, so the log and the response agree on one id.
async fn drop_malformed_request_id<B>(mut request: Request<B>) -> Request<B> {
    if let Some(id) = request.headers_mut().remove(X_REQUEST_ID)
        && is_valid_request_id(&id)
    {
        request.headers_mut().insert(X_REQUEST_ID, id);
    }
    request
}

fn is_valid_request_id(id: &HeaderValue) -> bool {
    let bytes = id.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn make_span<B>(request: &Request<B>) -> tracing::Span {
    tracing::info_span!(
        "request",
        method = %request.method(),
        uri = %request.uri().path(),
        request_id = %request_id(request),
    )
}

fn request_id<B>(request: &Request<B>) -> &str {
    request
        .headers()
        .get(X_REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    #[test]
    fn request_id_reads_header_or_dash() {
        let req = Request::builder()
            .header(X_REQUEST_ID, "abc")
            .body(Body::empty())
            .expect("request");
        assert_eq!(request_id(&req), "abc");
        let req = Request::builder().body(Body::empty()).expect("request");
        assert_eq!(request_id(&req), "-");
    }

    #[test]
    fn request_id_charset_and_length() {
        let ok = |s: &str| is_valid_request_id(&HeaderValue::from_str(s).expect("header value"));
        assert!(ok("a"));
        assert!(ok("proxy-assigned_42.v1"));
        assert!(ok(&"x".repeat(64)));
        assert!(!ok(""));
        assert!(!ok(&"x".repeat(65)));
        for bad in ["a b", "a/b", "a\tb", "id\"x", "a:b", "a=b"] {
            assert!(!ok(bad), "{bad:?}");
        }
        let obs = HeaderValue::from_bytes(b"caf\xe9").expect("obs-text");
        assert!(!is_valid_request_id(&obs));
    }

    #[tokio::test]
    async fn malformed_id_is_dropped_valid_kept() {
        let id_after = |v: Option<&'static str>| async move {
            let mut req = Request::builder();
            if let Some(v) = v {
                req = req.header(X_REQUEST_ID, v);
            }
            let req = drop_malformed_request_id(req.body(Body::empty()).expect("request")).await;
            req.headers()
                .get(X_REQUEST_ID)
                .map(|v| v.to_str().expect("ascii").to_owned())
        };
        assert_eq!(id_after(Some("abc-1")).await.as_deref(), Some("abc-1"));
        assert_eq!(id_after(Some("a b")).await, None);
        assert_eq!(id_after(None).await, None);

        let ids_after = |first: &'static str, second: &'static str| async move {
            let req = Request::builder()
                .header(X_REQUEST_ID, first)
                .header(X_REQUEST_ID, second)
                .body(Body::empty())
                .expect("request");
            let req = drop_malformed_request_id(req).await;
            req.headers()
                .get_all(X_REQUEST_ID)
                .iter()
                .map(|v| v.to_str().expect("ascii").to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids_after("abc-1", "a b").await, ["abc-1"]);
        assert_eq!(ids_after("abc-1", "def-2").await, ["abc-1"]);
        assert!(ids_after("a b", "abc-1").await.is_empty());
    }
}
