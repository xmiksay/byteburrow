//! Core WebDAV (RFC 4918) handler — the backbone of the `/dav` gateway.
//!
//! Every method is mapped onto ByteBurrow's existing [`Storage`] abstraction
//! and goes through the same authorization helpers as the REST API, so a DAV
//! client cannot exceed the rights a share grants.

use axum::{
    body::Body,
    extract::{Path as AxumPath, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use uuid::Uuid;

use crate::auth::Auth;
use crate::storage::{Storage, WriteError};
use crate::web::storage::storage_lookup_err;
use crate::web::{ApiError, AppState, bad_request, conflict, internal, not_found_msg};

use super::lock_methods::{lock_handler, unlock_handler};
use super::methods::*;
use super::mount::DavMount;

/// Largest request body buffered in memory — the XML of PROPFIND, REPORT,
/// LOCK and PROPPATCH. A PUT body is never buffered: it streams to disk.
pub const MAX_DAV_XML_BODY: usize = 4 * 1024 * 1024;

// Non-standard header names used by WebDAV (RFC 4918 §10).
pub(super) const H_DAV: HeaderName = HeaderName::from_static("dav");
pub(super) const H_DEPTH: HeaderName = HeaderName::from_static("depth");
pub(super) const H_IF: HeaderName = HeaderName::from_static("if");
pub(super) const H_LOCK_TOKEN: HeaderName = HeaderName::from_static("lock-token");
pub(super) const H_OVERWRITE: HeaderName = HeaderName::from_static("overwrite");
pub(super) const H_TIMEOUT: HeaderName = HeaderName::from_static("timeout");
pub(super) const H_MS_AUTHOR_VIA: HeaderName = HeaderName::from_static("ms-author-via");

/// `ANY /dav` — advertise the DAV protocol versions this server implements
/// (RFC 4918 §10.1). No auth: clients probe this before deciding to talk to us.
pub async fn root_handler() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (
                H_DAV,
                HeaderValue::from_static("1, 2, calendar-access, addressbook"),
            ),
            (H_MS_AUTHOR_VIA, HeaderValue::from_static("DAV")),
            (
                header::ALLOW,
                HeaderValue::from_static(
                    "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, MOVE, COPY, PROPFIND, PROPPATCH, LOCK, UNLOCK, REPORT",
                ),
            ),
        ],
    )
}

/// `ANY /dav/storage/{id}` (no trailing path) — treat the path as the storage
/// root (`""`). Axum's `/{*path}` requires a non-empty segment, so we add an
/// explicit root route.
pub async fn dispatch_root(
    auth: Auth,
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<Uuid>,
    request: Request,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    dispatch_inner(auth, &state, id, "", parts.method, parts.headers, body).await
}

/// `ANY /dav/storage/{id}/{*path}` — the main WebDAV entry point.
pub async fn dispatch(
    auth: Auth,
    State(state): State<Arc<AppState>>,
    AxumPath((id, path)): AxumPath<(Uuid, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    dispatch_inner(auth, &state, id, &path, parts.method, parts.headers, body).await
}

async fn dispatch_inner(
    auth: Auth,
    state: &Arc<AppState>,
    storage_id: Uuid,
    path: &str,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let storage = Storage::find_by_id(&state.db, storage_id)
        .await
        .map_err(|e| storage_lookup_err(e, storage_id))?;
    dispatch_mount(
        &auth,
        state,
        &DavMount::gateway(storage),
        path,
        method,
        headers,
        body,
    )
    .await
}

/// Run one WebDAV request on `path` (a storage path) of `mount`. Shared by
/// the `/dav` gateway and the Nextcloud virtual root (ADR 0017).
pub(crate) async fn dispatch_mount(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    path: &str,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let storage = &mount.storage;
    // Normalize: leading slash stripped, trailing slash kept as a "is
    // collection" hint. Empty path = storage root (a collection).
    let path = path.trim_start_matches('/');
    let trailing_slash = path.ends_with('/');
    let path = path.trim_end_matches('/');

    if method == Method::PUT {
        return put_handler(auth, state, mount, path, &headers, body).await;
    }
    let body = &axum::body::to_bytes(body, MAX_DAV_XML_BODY)
        .await
        .map_err(|e| bad_request(format!("Request body unreadable or too large: {e}")))?;

    // WebDAV/CalDAV/CardDAV use extension methods (PROPFIND, MKCALENDAR,
    // REPORT, …) that aren't in the HTTP standard set, so we dispatch on the
    // string form rather than `Method` variants.
    match method.as_str() {
        "OPTIONS" => Ok(options_response()),
        "GET" | "HEAD" => {
            get_handler(auth, state, mount, path, trailing_slash, &method, &headers).await
        }
        "DELETE" => delete_handler(auth, state, storage, path, &headers).await,
        "MKCOL" => mkcol_handler(auth, state, storage, path, &headers).await,
        "COPY" => copy_move_handler(auth, state, mount, path, &headers, false).await,
        "MOVE" => copy_move_handler(auth, state, mount, path, &headers, true).await,
        "PROPFIND" => {
            super::propfind::propfind(auth, state, mount, path, trailing_slash, &headers, body)
                .await
        }
        "PROPPATCH" => proppatch_handler(auth, state, mount, path, body).await,
        "LOCK" => lock_handler(auth, state, mount, path, trailing_slash, &headers, body).await,
        "UNLOCK" => unlock_handler(auth, state, storage.model.id, path, &headers).await,
        // CalDAV/CardDAV only on the gateway: their hrefs are gateway URLs.
        "MKCALENDAR" if !mount.is_nextcloud() => {
            super::caldav::mkcalendar(auth, state, storage, path).await
        }
        "REPORT" if !mount.is_nextcloud() => {
            super::caldav::report_dispatcher(auth, state, mount, path, body.as_ref()).await
        }
        _ => Err(bad_request(format!("Unsupported DAV method: {method}"))),
    }
}

// ---------------------------------------------------------------------------
// OPTIONS
// ---------------------------------------------------------------------------

fn options_response() -> Response {
    (
        StatusCode::OK,
        [
            (H_DAV, HeaderValue::from_static("1, 2, calendar-access, addressbook")),
            (
                header::ALLOW,
                HeaderValue::from_static(
                    "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, MOVE, COPY, PROPFIND, PROPPATCH, LOCK, UNLOCK, REPORT",
                ),
            ),
        ],
    )
        .into_response()
}

pub fn parse_depth(headers: &HeaderMap) -> u8 {
    headers
        .get(&H_DEPTH)
        .and_then(|v| v.to_str().ok())
        .map(|s| match s.trim() {
            "0" => 0,
            "1" => 1,
            s if s.eq_ignore_ascii_case("infinity") => 255,
            _ => 1,
        })
        .unwrap_or(1)
    // RFC 4918 §9.1 makes infinity the PROPFIND default, but a whole subtree
    // would be buffered in memory: an absent Depth means 1, and PROPFIND
    // refuses an explicit infinity only on a collection
    // (`propfind-finite-depth`); on a file it is Depth 0.
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(super) fn map_io_to_api(e: std::io::Error, path: &str) -> ApiError {
    if crate::storage::is_storage_moved(&e) {
        return conflict(crate::web::content::STORAGE_MOVED);
    }
    match e.kind() {
        std::io::ErrorKind::NotFound => not_found_msg(format!("Resource not found: {path}")),
        std::io::ErrorKind::PermissionDenied => internal(format!("Permission denied: {path}")),
        std::io::ErrorKind::InvalidInput => bad_request(format!("Invalid path: {path}")),
        std::io::ErrorKind::AlreadyExists => conflict(format!("Already exists: {path}")),
        std::io::ErrorKind::CrossesDevices => ApiError::BadGateway {
            msg: crate::storage::CROSSES_DEVICES.to_string(),
        },
        _ => internal(e.to_string()),
    }
}

/// Map a failed write-path call (`Storage::put`/`mkdir`/`rename`/…).
pub(crate) fn map_write_err(e: WriteError, path: &str) -> ApiError {
    match e {
        WriteError::Io(e) if e.kind() == std::io::ErrorKind::FileTooLarge => {
            ApiError::TooLarge { msg: e.to_string() }
        }
        WriteError::Io(e) => map_io_to_api(e, path),
        WriteError::Db(e) => ApiError::Db(e),
    }
}

/// HTML-escape `&`, `<`, `>`, and `"`.
///
/// This escapes `"` as `&quot;` unconditionally. Escaping a double quote in
/// HTML element content is harmless, and escaping it inside an attribute value
/// (e.g. `href="…"`) is *required* — a filename containing `"` would otherwise
/// break out of the attribute and allow attribute-injection / XSS. Keep this
/// in sync with [`super::util::push_escaped`] (which also escapes quotes when
/// `is_attr` is set, though there that flag is always-on for hrefs).
pub fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_html_escapes_quotes() {
        // Regression for H5: a double quote must be escaped so it cannot break
        // out of an `href="…"` attribute.
        assert_eq!(escape_html(r#"a"b"#), "a&quot;b");
        assert_eq!(escape_html("<>&\""), "&lt;&gt;&amp;&quot;");
        // & is escaped first, so a literal &quot; survives intact.
        assert_eq!(escape_html("&"), "&amp;");
    }

    /// A write refused because the storage moved (`storage::lock`) is a
    /// 409 the client may retry, on every door — never a 500; a genuine
    /// `EBUSY` from the OS stays a 500.
    #[test]
    fn a_moved_storage_is_a_conflict() {
        use std::io::{Error, ErrorKind};
        let moved = || Error::new(ErrorKind::ResourceBusy, crate::storage::StorageMoved);
        for err in [
            map_io_to_api(moved(), "a.txt"),
            crate::web::content::read_err(moved()),
            map_write_err(WriteError::Io(moved()), "a.txt"),
        ] {
            assert!(
                matches!(&err, ApiError::Conflict { msg } if msg.contains("retry")),
                "{err:?}"
            );
        }
        let busy = || Error::from_raw_os_error(16);
        for err in [
            map_io_to_api(busy(), "a.txt"),
            crate::web::content::read_err(busy()),
            map_write_err(WriteError::Io(busy()), "a.txt"),
        ] {
            assert!(matches!(&err, ApiError::Internal { .. }), "{err:?}");
        }
    }

    /// A rename across filesystems (`EXDEV`, ADR 0023) is a 502 to DAV
    /// MOVE (RFC 4918 §9.9.4) and a 409 to REST, with the same clear
    /// message — never an opaque 500.
    #[test]
    fn a_cross_device_rename_is_502_over_dav_and_409_over_rest() {
        use axum::response::IntoResponse;
        use std::io::Error;
        let exdev = || WriteError::Io(Error::from_raw_os_error(18));
        let dav = map_write_err(exdev(), "a.txt");
        assert!(
            matches!(&dav, ApiError::BadGateway { msg } if msg == crate::storage::CROSSES_DEVICES),
            "{dav:?}"
        );
        assert_eq!(dav.into_response().status(), StatusCode::BAD_GATEWAY);
        let rest = crate::web::entries::write_err(exdev());
        assert!(
            matches!(&rest, ApiError::Conflict { msg } if msg == crate::storage::CROSSES_DEVICES),
            "{rest:?}"
        );
        assert_eq!(rest.into_response().status(), StatusCode::CONFLICT);
    }
}
