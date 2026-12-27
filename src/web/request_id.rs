//! Per-request ids and the HTTP trace span.
//!
//! Every request gets an `x-request-id` (a fresh UUID unless the client or a
//! reverse proxy already sent one), echoed on the response and recorded on the
//! request's tracing span. Errors logged while handling the request — e.g. the
//! detail behind a generic 500 body ([`crate::web::INTERNAL_BODY`]) — therefore
//! carry the same id the client sees, so a report can be matched to the log.
//!
//! The span records the path with a public share token redacted
//! (`/s/{token}/…`, ADR 0016); the `X-Share-Token` header is never recorded.

use axum::{
    Router,
    http::{HeaderName, Request},
};
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

pub const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// Wrap `router` in the trace layer plus request-id assignment and
/// propagation. Layer order matters: the id is set outermost so the trace
/// span created inside it can read the header.
pub fn apply<S>(router: Router<S>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router
        .layer(TraceLayer::new_for_http().make_span_with(make_span))
        .layer(PropagateRequestIdLayer::new(X_REQUEST_ID))
        .layer(SetRequestIdLayer::new(X_REQUEST_ID, MakeRequestUuid))
}

fn make_span<B>(request: &Request<B>) -> tracing::Span {
    tracing::info_span!(
        "request",
        method = %request.method(),
        uri = %redact_path(request.uri().path()),
        request_id = %request_id(request),
    )
}

/// `path` with the token of a public share link (`/s/{token}/…`) replaced.
pub fn redact_path(path: &str) -> std::borrow::Cow<'_, str> {
    match path.strip_prefix("/s/") {
        Some(rest) => {
            let tail = rest.find('/').map_or("", |i| &rest[i..]);
            format!("/s/[redacted]{tail}").into()
        }
        None => path.into(),
    }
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
    fn share_tokens_are_redacted_from_paths() {
        assert_eq!(redact_path("/s/abc123"), "/s/[redacted]");
        assert_eq!(redact_path("/s/abc123/"), "/s/[redacted]/");
        assert_eq!(redact_path("/s/abc123/a/b.txt"), "/s/[redacted]/a/b.txt");
        assert_eq!(
            redact_path("/api/storage/1/raw/s/x"),
            "/api/storage/1/raw/s/x"
        );
        assert_eq!(redact_path("/sx/abc"), "/sx/abc");
    }
}
