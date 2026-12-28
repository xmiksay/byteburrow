//! Path validation at the request boundary (ADR 0005).
//!
//! Every storage-scoped request path — the URL path of the storage routes
//! (`/api/storage/{id}/...`), the share-token routes (`/api/share/...`,
//! `/s/{token}/...`) and the WebDAV/CalDAV/CardDAV gateway including its
//! `Destination` header, plus the `?path=` query of the JSON routes — is
//! checked here, after percent-decoding, before any extractor or authorization
//! helper runs. A path with a `.` or `..` segment, a NUL or any other control
//! character is rejected with 400. Body-borne paths are validated by
//! [`crate::web::scope::Scope`] before authorization.
//!
//! Why reject instead of normalize: the authorization helpers match a share's
//! subtree by path prefix (`path_prefixes` in `web/authz.rs`) and do not collapse
//! `..`, so a recipient of `shared` asking for `shared/../private/x` would pass
//! the prefix check while the filesystem resolves outside the share.
//! [`Storage::resolve_safe_path`](crate::storage::Storage) only confines to the
//! storage root, not to a share. No legitimate client needs dot segments, so the
//! simplest correct rule is to refuse them outright.

use axum::{extract::Request, http::HeaderName, middleware::Next, response::IntoResponse};
use percent_encoding::percent_decode_str;

use crate::web::{ApiError, bad_request};

const DESTINATION: HeaderName = HeaderName::from_static("destination");

/// Reject an already-decoded path containing a `.`/`..` segment or any
/// control character (NUL included). Empty segments (`a//b`, leading or
/// trailing `/`) are harmless and allowed.
pub fn validate(path: &str) -> Result<(), ApiError> {
    if path.chars().any(char::is_control) {
        return Err(bad_request("Path contains a control character"));
    }
    if path.split('/').any(|seg| seg == "." || seg == "..") {
        return Err(bad_request("Path contains a '.' or '..' segment"));
    }
    Ok(())
}

/// Percent-decode a raw URL path and validate it, returning the decoded
/// string. Invalid UTF-8 after decoding is rejected as well.
pub fn decode(raw: &str) -> Result<String, ApiError> {
    let decoded = percent_decode_str(raw)
        .decode_utf8()
        .map_err(|_| bad_request("Path is not valid UTF-8"))?;
    validate(&decoded)?;
    Ok(decoded.into_owned())
}

/// `from_fn` middleware: validate the request path, every `path` query
/// parameter and, when present, the path of the WebDAV `Destination` header. Layered on the storage and DAV
/// routers so it runs before the `Auth` extractor and every handler.
pub async fn reject_unsafe_paths(request: Request, next: Next) -> axum::response::Response {
    if let Err(e) = check_request(&request) {
        return e.into_response();
    }
    next.run(request).await
}

fn check_request(request: &Request) -> Result<(), ApiError> {
    decode(request.uri().path())?;
    if let Some(query) = request.uri().query() {
        for (key, value) in form_urlencoded::parse(query.as_bytes()) {
            if key == "path" {
                validate(&value)?;
            }
        }
    }
    if let Some(dest) = request.headers().get(&DESTINATION) {
        destination_path(dest.as_bytes())?;
    }
    Ok(())
}

/// Extract, percent-decode and validate the path component of a WebDAV
/// `Destination` header (an absolute URI or an absolute path).
pub fn destination_path(raw: &[u8]) -> Result<String, ApiError> {
    let raw = std::str::from_utf8(raw).map_err(|_| bad_request("Invalid Destination header"))?;
    let uri: axum::http::Uri = raw
        .parse()
        .map_err(|_| bad_request("Invalid Destination URI"))?;
    decode(uri.path())
}

/// The `{*path}` wildcard of a raw route, percent-decoded; empty when the
/// route has none (`/api/share/raw`, the shared file itself).
pub struct Wildcard(pub String);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Wildcard {
    type Rejection = axum::response::Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let params = axum::extract::RawPathParams::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        let path = params
            .iter()
            .find(|(k, _)| *k == "path")
            .map(|(_, v)| v.to_string())
            .unwrap_or_default();
        Ok(Self(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_ordinary_paths() {
        for p in [
            "",
            "a",
            "a/b.txt",
            "dir/",
            "/a//b",
            "..hidden",
            "a..b",
            ".config/x",
        ] {
            assert!(validate(p).is_ok(), "{p:?} should be accepted");
        }
    }

    #[test]
    fn rejects_dot_segments() {
        for p in [
            "..",
            ".",
            "a/../b",
            "a/./b",
            "../x",
            "x/..",
            "shared/../private/x",
        ] {
            assert!(validate(p).is_err(), "{p:?} should be rejected");
        }
    }

    #[test]
    fn rejects_control_characters() {
        for p in ["a\0b", "a\nb", "a\rb", "a\tb", "a\u{7f}b", "a\u{85}b"] {
            assert!(validate(p).is_err(), "{p:?} should be rejected");
        }
    }

    #[test]
    fn decode_catches_encoded_traversal() {
        for p in [
            "/storage/1/list/%2e%2e/x",
            "/storage/1/list/%2E%2E/x",
            "/storage/1/list/shared%2F..%2Fprivate",
            "/x/%00",
            "/x/%0a",
        ] {
            assert!(decode(p).is_err(), "{p:?} should be rejected");
        }
        assert_eq!(decode("/a%20b/c").expect("valid"), "/a b/c");
    }

    #[test]
    fn query_path_is_checked_form_decoded() {
        let check = |uri: &str| {
            let req = Request::builder()
                .uri(uri)
                .body(axum::body::Body::empty())
                .expect("req");
            check_request(&req)
        };
        assert!(check("/api/storage/1/entries?path=a%20b/c").is_ok());
        assert!(check("/api/storage/1/entries?path=a+b&x=..").is_ok());
        for bad in [
            "/api/storage/1/entries?path=..",
            "/api/storage/1/entries?path=shared%2F..%2Fsecret",
            "/api/storage/1/entries?x=1&path=a/./b",
            "/api/storage/1/entries?path=a%00",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn decode_rejects_invalid_utf8() {
        assert!(decode("/a/%ff").is_err());
    }

    #[test]
    fn destination_path_handles_absolute_uri_and_path() {
        assert_eq!(
            destination_path(b"http://host/dav/storage/1/a%20b").expect("valid"),
            "/dav/storage/1/a b"
        );
        assert_eq!(
            destination_path(b"/dav/storage/1/x").expect("valid"),
            "/dav/storage/1/x"
        );
        assert!(destination_path(b"http://host/dav/storage/1/../2/x").is_err());
        assert!(destination_path(b"/dav/storage/1/%2e%2e/x").is_err());
    }
}
