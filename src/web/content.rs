//! The one response builder for file bytes (ADR 0016, issue #90): raw
//! downloads, the browsable index, public share links and DAV GET all build
//! their file responses here from the backend-independent read API
//! ([`Storage::stat`] + [`Storage::read_range`]) — never from a local path.
//!
//! It handles a single `Range` (206 / 416), `ETag` + `If-None-Match` (304),
//! `If-Range`, `Last-Modified`, `Content-Type`, `Content-Length` and
//! `Content-Disposition` (inline, or attachment for `?download=1`) with a
//! safely encoded file name, and `Cache-Control: private, no-cache`. The
//! body is streamed, never buffered.

use crate::storage::{ObjectStat, Storage};
use crate::web::{ApiError, bad_request, conflict, internal, not_found_msg};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

/// The answer to a write refused because its storage's location changed
/// meanwhile ([`crate::storage::StorageMoved`]): a retry succeeds.
pub const STORAGE_MOVED: &str = "The storage's location changed during the write, retry";

/// Map a read-side [`std::io::Error`] to an `ApiError`: missing (also a path
/// *under* a regular file) → 404, escape / invalid path → 400, a directory
/// where a file is expected, a file that changed while being read or a
/// storage that moved during a write → 409.
/// The path is not echoed (it may be a storage
/// path a share-token holder must not learn).
pub fn read_err(e: std::io::Error) -> ApiError {
    use std::io::ErrorKind;
    if crate::storage::is_storage_moved(&e) {
        return conflict(STORAGE_MOVED);
    }
    match e.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => not_found_msg("File not found"),
        ErrorKind::PermissionDenied | ErrorKind::InvalidInput => bad_request("Invalid path"),
        ErrorKind::AlreadyExists => conflict("Already exists"),
        ErrorKind::IsADirectory => conflict("Is a directory"),
        ErrorKind::UnexpectedEof => conflict("File changed while reading, retry"),
        ErrorKind::CrossesDevices => conflict(crate::storage::CROSSES_DEVICES),
        _ => internal(format!("read failed: {e}")),
    }
}

/// Serve the regular file at `path` (already authorized) as a response to
/// `method` with the request's conditional/range `headers`. `download` sets
/// `Content-Disposition: attachment`.
pub async fn file_response(
    db: &sea_orm::DatabaseConnection,
    storage: &Storage,
    path: &str,
    method: &Method,
    headers: &HeaderMap,
    download: bool,
) -> Result<Response, ApiError> {
    let stat = storage.stat_stored(db, path).await.map_err(read_err)?;
    if !stat.is_file() {
        return Err(not_found_msg("File not found"));
    }
    stat_response(storage, path, &stat, method, headers, download).await
}

/// [`file_response`] for a caller that already holds the stat.
pub async fn stat_response(
    storage: &Storage,
    path: &str,
    stat: &ObjectStat,
    method: &Method,
    headers: &HeaderMap,
    download: bool,
) -> Result<Response, ApiError> {
    if !stat.is_file() {
        return Err(not_found_msg("File not found"));
    }
    let mut out = HeaderMap::new();
    out.insert(header::ETAG, value(&stat.etag)?);
    out.insert(header::LAST_MODIFIED, value(&http_date(stat))?);
    out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    // Access-controlled content: no shared cache may keep it, and a browser
    // revalidates (cheap via ETag/304) so a revoked share or a changed file
    // is never served from cache. Public links (`/s/`) override this with
    // `no-cache`.
    out.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );

    if if_none_match(headers, &stat.etag) {
        return Ok((StatusCode::NOT_MODIFIED, out).into_response());
    }

    let name = path.rsplit('/').next().unwrap_or(path);
    out.insert(header::CONTENT_TYPE, value(&stat.content_type)?);
    if !is_passive_content(&stat.content_type) {
        // User content shares the app's origin (and its session cookie):
        // anything a browser might render as a script-running document
        // (HTML, SVG, any XML family type, XSLT, …) renders in an
        // opaque-origin sandbox, never as the app.
        out.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox"),
        );
    }
    out.insert(
        header::CONTENT_DISPOSITION,
        value(&content_disposition(name, download))?,
    );

    let (status, range) = match requested_range(headers, &stat.etag, stat.size) {
        RangeSpec::Full => (StatusCode::OK, 0..stat.size),
        RangeSpec::Partial(start, end) => {
            let content_range = format!("bytes {start}-{end}/{}", stat.size);
            out.insert(header::CONTENT_RANGE, value(&content_range)?);
            (StatusCode::PARTIAL_CONTENT, start..end + 1)
        }
        RangeSpec::Unsatisfiable => {
            let content_range = format!("bytes */{}", stat.size);
            out.insert(header::CONTENT_RANGE, value(&content_range)?);
            return Ok((StatusCode::RANGE_NOT_SATISFIABLE, out).into_response());
        }
    };
    out.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from(range.end - range.start),
    );

    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(storage.read_range(path, range).await.map_err(read_err)?)
    };
    Ok((status, out, body).into_response())
}

/// Content types a browser never renders as a script-running document. An
/// allowlist, so a type nobody thought of (`application/rss+xml`,
/// `text/xsl`, …) is sandboxed by default. PDF stays out of the sandbox:
/// browsers refuse to show a sandboxed PDF and its viewer runs no page script.
fn is_passive_content(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let top = media.split('/').next().unwrap_or_default();
    match top {
        "image" => !media.contains("svg") && !media.ends_with("+xml"),
        "audio" | "video" => true,
        _ => matches!(
            media.as_str(),
            "text/plain" | "application/pdf" | "application/octet-stream"
        ),
    }
}

fn value(s: &str) -> Result<HeaderValue, ApiError> {
    HeaderValue::from_str(s).map_err(|e| internal(format!("invalid header value: {e}")))
}

/// IMF-fixdate (RFC 9110 §5.6.7).
fn http_date(stat: &ObjectStat) -> String {
    stat.modified_at
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

/// `If-None-Match` lists `etag` (weak comparison) or is `*`.
fn if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    let Some(v) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    v.split(',')
        .map(|t| t.trim().trim_start_matches("W/"))
        .any(|t| t == "*" || t == etag)
}

#[derive(Debug, PartialEq, Eq)]
enum RangeSpec {
    Full,
    /// Inclusive byte offsets.
    Partial(u64, u64),
    Unsatisfiable,
}

/// The single byte range to serve. A malformed or multi-range header, or an
/// `If-Range` that no longer matches, falls back to the full body (RFC 9110
/// §14.2 lets a server ignore `Range`).
fn requested_range(headers: &HeaderMap, etag: &str, size: u64) -> RangeSpec {
    let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) else {
        return RangeSpec::Full;
    };
    if let Some(if_range) = headers.get(header::IF_RANGE)
        && if_range.as_bytes() != etag.as_bytes()
    {
        return RangeSpec::Full;
    }
    parse_range(range, size)
}

fn parse_range(range: &str, size: u64) -> RangeSpec {
    let Some(spec) = range.trim().strip_prefix("bytes=") else {
        return RangeSpec::Full;
    };
    if spec.contains(',') {
        return RangeSpec::Full;
    }
    let Some((first, last)) = spec.trim().split_once('-') else {
        return RangeSpec::Full;
    };
    let (first, last) = (first.trim(), last.trim());
    let bounds = match (first.is_empty(), last.is_empty()) {
        // `bytes=-N`: the last N bytes.
        (true, false) => match last.parse::<u64>() {
            Ok(0) => return RangeSpec::Unsatisfiable,
            Ok(n) => (size.saturating_sub(n), size.saturating_sub(1)),
            Err(_) => return RangeSpec::Full,
        },
        (false, _) => {
            let Ok(start) = first.parse::<u64>() else {
                return RangeSpec::Full;
            };
            let end = if last.is_empty() {
                size.saturating_sub(1)
            } else {
                match last.parse::<u64>() {
                    Ok(end) if end >= start => end.min(size.saturating_sub(1)),
                    _ => return RangeSpec::Full,
                }
            };
            (start, end)
        }
        (true, true) => return RangeSpec::Full,
    };
    if size == 0 || bounds.0 >= size {
        return RangeSpec::Unsatisfiable;
    }
    RangeSpec::Partial(bounds.0, bounds.1)
}

/// RFC 5987 `attr-char`s pass; everything else is percent-encoded.
const ATTR_CHAR: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'!')
    .remove(b'#')
    .remove(b'$')
    .remove(b'&')
    .remove(b'+')
    .remove(b'-')
    .remove(b'.')
    .remove(b'^')
    .remove(b'_')
    .remove(b'`')
    .remove(b'|')
    .remove(b'~');

/// `inline`/`attachment` with an ASCII `filename` fallback (quotes,
/// backslashes, controls and non-ASCII replaced) and the exact UTF-8 name in
/// `filename*` (RFC 6266).
pub fn content_disposition(name: &str, download: bool) -> String {
    let kind = if download { "attachment" } else { "inline" };
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded = utf8_percent_encode(name, ATTR_CHAR);
    format!("{kind}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_ranges() {
        assert_eq!(parse_range("bytes=0-3", 10), RangeSpec::Partial(0, 3));
        assert_eq!(parse_range("bytes=4-", 10), RangeSpec::Partial(4, 9));
        assert_eq!(parse_range("bytes=-3", 10), RangeSpec::Partial(7, 9));
        assert_eq!(parse_range("bytes=-30", 10), RangeSpec::Partial(0, 9));
        // An end past the size is clamped.
        assert_eq!(parse_range("bytes=8-100", 10), RangeSpec::Partial(8, 9));
    }

    #[test]
    fn unsatisfiable_and_ignored_ranges() {
        assert_eq!(parse_range("bytes=10-", 10), RangeSpec::Unsatisfiable);
        assert_eq!(parse_range("bytes=-0", 10), RangeSpec::Unsatisfiable);
        assert_eq!(parse_range("bytes=0-", 0), RangeSpec::Unsatisfiable);
        for ignored in [
            "items=0-1",
            "bytes=0-1,4-5",
            "bytes=5-2",
            "bytes=x-",
            "bytes=-",
        ] {
            assert_eq!(parse_range(ignored, 10), RangeSpec::Full, "{ignored}");
        }
    }

    #[test]
    fn if_range_mismatch_serves_full_body() {
        let mut h = HeaderMap::new();
        h.insert(header::RANGE, HeaderValue::from_static("bytes=0-1"));
        assert_eq!(requested_range(&h, "\"a\"", 10), RangeSpec::Partial(0, 1));
        h.insert(header::IF_RANGE, HeaderValue::from_static("\"b\""));
        assert_eq!(requested_range(&h, "\"a\"", 10), RangeSpec::Full);
        h.insert(header::IF_RANGE, HeaderValue::from_static("\"a\""));
        assert_eq!(requested_range(&h, "\"a\"", 10), RangeSpec::Partial(0, 1));
    }

    #[test]
    fn if_none_match_compares_weakly() {
        let mut h = HeaderMap::new();
        assert!(!if_none_match(&h, "\"a\""));
        h.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("\"x\", W/\"a\""),
        );
        assert!(if_none_match(&h, "\"a\""));
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(if_none_match(&h, "\"a\""));
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("\"b\""));
        assert!(!if_none_match(&h, "\"a\""));
    }

    #[test]
    fn only_passive_content_types_escape_the_sandbox() {
        for t in [
            "text/html",
            "image/svg+xml",
            "application/xhtml+xml",
            "application/rss+xml",
            "application/atom+xml",
            "application/mathml+xml",
            "text/xsl",
            "application/xslt+xml",
            "text/xml",
            "application/json",
            "",
        ] {
            assert!(!is_passive_content(t), "{t}");
        }
        for t in [
            "text/plain",
            "text/plain; charset=utf-8",
            "image/png",
            "IMAGE/JPEG",
            "application/pdf",
            "application/octet-stream",
            "video/mp4",
            "audio/mpeg",
        ] {
            assert!(is_passive_content(t), "{t}");
        }
    }

    #[test]
    fn not_a_directory_is_404_and_is_a_directory_is_409() {
        use std::io::{Error, ErrorKind};
        assert!(matches!(
            read_err(Error::from(ErrorKind::NotADirectory)),
            ApiError::NotFoundMsg { .. }
        ));
        assert!(matches!(
            read_err(Error::from(ErrorKind::IsADirectory)),
            ApiError::Conflict { .. }
        ));
    }

    #[test]
    fn content_disposition_encodes_names_safely() {
        assert_eq!(
            content_disposition("a.txt", false),
            "inline; filename=\"a.txt\"; filename*=UTF-8''a.txt"
        );
        assert_eq!(
            content_disposition("my \"x\" #?%.txt", true),
            "attachment; filename=\"my _x_ #?%.txt\"; \
             filename*=UTF-8''my%20%22x%22%20#%3F%25.txt"
        );
        assert_eq!(
            content_disposition("čaj.md", true),
            "attachment; filename=\"_aj.md\"; filename*=UTF-8''%C4%8Daj.md"
        );
        // Always a valid header value.
        assert!(HeaderValue::from_str(&content_disposition("a\nb\u{7f}", true)).is_ok());
    }
}
