//! Parsing of the WebDAV `Destination` header (RFC 4918 §10.3) for COPY/MOVE.

use axum::http::{HeaderMap, HeaderName};
use uuid::Uuid;

use crate::web::{ApiError, bad_request, safe_path};

const H_DESTINATION: HeaderName = HeaderName::from_static("destination");

/// Resolve `Destination` to a path within `source_storage_id`.
///
/// The header is percent-decoded and validated like any request path (no dot
/// segments, no control characters). Cross-storage COPY/MOVE is rejected: the
/// handlers operate on a single [`Storage`](crate::storage::Storage), so a
/// different target storage id could only be authorized against one storage
/// while writing into another.
pub fn parse(headers: &HeaderMap, source_storage_id: Uuid) -> Result<String, ApiError> {
    let raw = headers
        .get(&H_DESTINATION)
        .ok_or_else(|| bad_request("Destination header required"))?;
    let path = safe_path::destination_path(raw.as_bytes())?;
    let rest = path
        .strip_prefix("/dav/storage/")
        .ok_or_else(|| bad_request("Destination must be under /dav/storage/"))?;
    let (storage_id, dest) = rest
        .split_once('/')
        .ok_or_else(|| bad_request("Destination must include a storage id and path"))?;
    let storage_id: Uuid = storage_id
        .parse()
        .map_err(|_| bad_request("Invalid storage id in Destination"))?;
    if storage_id != source_storage_id {
        return Err(bad_request("Cross-storage COPY/MOVE not supported"));
    }
    let dest = dest.trim_matches('/');
    if dest.is_empty() {
        return Err(bad_request(
            "Destination must name a path inside the storage",
        ));
    }
    Ok(dest.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(dest: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(H_DESTINATION, HeaderValue::from_str(dest).expect("header"));
        h
    }

    #[test]
    fn parses_and_decodes_same_storage_destination() {
        assert_eq!(
            parse(
                &headers("http://h/dav/storage/00000000-0000-0000-0000-000000000007/a%20b/c.txt"),
                Uuid::from_u128(7)
            )
            .expect("ok"),
            "a b/c.txt"
        );
        assert_eq!(
            parse(
                &headers("/dav/storage/00000000-0000-0000-0000-000000000007/dir/"),
                Uuid::from_u128(7)
            )
            .expect("ok"),
            "dir"
        );
    }

    #[test]
    fn rejects_cross_storage() {
        assert!(
            parse(
                &headers("/dav/storage/00000000-0000-0000-0000-000000000008/x"),
                Uuid::from_u128(7)
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_traversal_and_bad_shapes() {
        for d in [
            "/dav/storage/00000000-0000-0000-0000-000000000007/../x",
            "/dav/storage/00000000-0000-0000-0000-000000000007/a/%2e%2e/x",
            "/dav/storage/00000000-0000-0000-0000-000000000007/a%2F..%2Fx",
            "/elsewhere/7/x",
            "/dav/storage/00000000-0000-0000-0000-000000000007",
            "/dav/storage/00000000-0000-0000-0000-000000000007/",
            "/dav/storage/abc/x",
        ] {
            assert!(
                parse(&headers(d), Uuid::from_u128(7)).is_err(),
                "{d:?} should be rejected"
            );
        }
        assert!(parse(&HeaderMap::new(), Uuid::from_u128(7)).is_err());
    }
}
