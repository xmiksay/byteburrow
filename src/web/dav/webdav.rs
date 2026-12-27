//! Core WebDAV (RFC 4918) handler — the backbone of the `/dav` gateway.
//!
//! Every method is mapped onto ByteBurrow's existing [`Storage`] abstraction
//! and goes through the same authorization helpers as the REST API, so a DAV
//! client cannot exceed the rights a share grants.

use axum::{
    body::{Body, Bytes},
    extract::{Path as AxumPath, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;

use crate::auth::Auth;
use crate::storage::{Storage, WriteError, etag};
use crate::web::content::stat_response;
use crate::web::index::{dav_listing, encode_path};
use crate::web::storage::storage_lookup_err;
use crate::web::{
    ApiError, AppState, bad_request, conflict, internal, not_found_msg,
    require_storage_path_access, require_storage_path_write_access, storage_path_access,
};

use super::util::{
    DavResponse, LockManager, check_lock_for_write, delete_lock_async, if_header_tokens,
    multistatus, parse_timeout, persist_lock,
};

/// Largest request body buffered in memory — the XML of PROPFIND, REPORT,
/// LOCK and PROPPATCH. A PUT body is never buffered: it streams to disk.
const MAX_DAV_XML_BODY: usize = 4 * 1024 * 1024;

// Non-standard header names used by WebDAV (RFC 4918 §10).
const H_DAV: HeaderName = HeaderName::from_static("dav");
const H_DEPTH: HeaderName = HeaderName::from_static("depth");
const H_IF: HeaderName = HeaderName::from_static("if");
const H_LOCK_TOKEN: HeaderName = HeaderName::from_static("lock-token");
const H_OVERWRITE: HeaderName = HeaderName::from_static("overwrite");
const H_TIMEOUT: HeaderName = HeaderName::from_static("timeout");
const H_MS_AUTHOR_VIA: HeaderName = HeaderName::from_static("ms-author-via");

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
    AxumPath(id): AxumPath<i32>,
    request: Request,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    dispatch_inner(auth, &state, id, "", parts.method, parts.headers, body).await
}

/// `ANY /dav/storage/{id}/{*path}` — the main WebDAV entry point.
pub async fn dispatch(
    auth: Auth,
    State(state): State<Arc<AppState>>,
    AxumPath((id, path)): AxumPath<(i32, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    dispatch_inner(auth, &state, id, &path, parts.method, parts.headers, body).await
}

async fn dispatch_inner(
    auth: Auth,
    state: &Arc<AppState>,
    storage_id: i32,
    path: &str,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let storage = Storage::find_by_id(&state.db, storage_id)
        .await
        .map_err(|e| storage_lookup_err(e, storage_id))?;

    // Normalize: leading slash stripped, trailing slash kept as a "is
    // collection" hint. Empty path = storage root (a collection).
    let path = path.trim_start_matches('/');
    let trailing_slash = path.ends_with('/');
    let path = path.trim_end_matches('/');

    if method == Method::PUT {
        return put_handler(&auth, state, &storage, path, &headers, body).await;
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
            get_handler(
                &auth,
                state,
                &storage,
                path,
                trailing_slash,
                &method,
                &headers,
            )
            .await
        }
        "DELETE" => delete_handler(&auth, state, &storage, path, &headers).await,
        "MKCOL" => mkcol_handler(&auth, state, &storage, path, &headers).await,
        "MKCALENDAR" => super::caldav::mkcalendar(&auth, state, &storage, path).await,
        "COPY" => copy_move_handler(&auth, state, &storage, path, &headers, false).await,
        "MOVE" => copy_move_handler(&auth, state, &storage, path, &headers, true).await,
        "PROPFIND" => {
            super::propfind::propfind(&auth, state, &storage, path, trailing_slash, &headers, body)
                .await
        }
        "PROPPATCH" => proppatch_handler(&auth, state, &storage, path, body).await,
        "LOCK" => lock_handler(&auth, state, &storage, path, trailing_slash, &headers, body).await,
        "UNLOCK" => unlock_handler(&auth, state, storage.model.id, path, &headers).await,
        "REPORT" => {
            super::caldav::report_dispatcher(&auth, state, &storage, path, body.as_ref()).await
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

// ---------------------------------------------------------------------------
// GET / HEAD
// ---------------------------------------------------------------------------

async fn get_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    storage: &Storage,
    path: &str,
    trailing_slash: bool,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let access = storage_path_access(auth, &storage.model, path, false, &state.db).await?;

    let stat = storage
        .stat(path)
        .await
        .map_err(|e| map_io_to_api(e, path))?;

    if stat.is_dir() {
        // A directory GET without trailing slash → redirect clients to add
        // one (RFC 4918 §8.3). Many clients rely on this to know the resource
        // is a collection.
        if !trailing_slash && !path.is_empty() {
            return redirect_to_collection(storage.model.id, path);
        }
        return dav_listing(state, storage, path, access.within()).await;
    }

    // The shared read API response (Range, ETag, conditional GET; HEAD
    // carries no body).
    stat_response(storage, path, &stat, method, headers, false).await
}

fn redirect_to_collection(storage_id: i32, path: &str) -> Result<Response, ApiError> {
    // The path is user-controlled: percent-encode it so it is always a valid
    // header value (and a valid URL).
    let loc = format!("/dav/storage/{storage_id}/{}/", encode_path(path));
    let mut headers = HeaderMap::new();
    headers.insert(header::LOCATION, header_value(&loc)?);
    Ok((StatusCode::MOVED_PERMANENTLY, headers, Body::empty()).into_response())
}

/// Build a header value from a computed string without panicking.
fn header_value(s: &str) -> Result<HeaderValue, ApiError> {
    HeaderValue::from_str(s).map_err(|e| internal(format!("invalid header value: {e}")))
}

// ---------------------------------------------------------------------------
// PUT
// ---------------------------------------------------------------------------

async fn put_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    storage: &Storage,
    path: &str,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    if path.is_empty() {
        return Err(bad_request("Cannot PUT to storage root"));
    }
    require_storage_path_write_access(auth, &storage.model, path, &state.db).await?;

    // C4 Part B: enforce exclusive locks held by other users before mutating.
    enforce_lock_for_write(
        storage.model.id,
        path,
        auth,
        &if_header_tokens(headers.get(&H_IF)),
    )?;

    // Streamed to disk and hashed on the way; the row is written in the
    // same transaction (ADR 0011).
    let row = storage
        .put(
            &state.db,
            path,
            body.into_data_stream(),
            state.config.max_upload_bytes,
        )
        .await
        .map_err(|e| map_write_err(e, path))?;
    let etag = etag(row.size as u64, row.modified_at.and_utc());

    let mut headers = HeaderMap::new();
    headers.insert(header::ETAG, header_value(&etag)?);
    Ok((StatusCode::CREATED, headers, Body::empty()).into_response())
}

// ---------------------------------------------------------------------------
// DELETE
// ---------------------------------------------------------------------------

async fn delete_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    storage: &Storage,
    path: &str,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    if path.is_empty() {
        return Err(bad_request("Cannot DELETE storage root"));
    }
    require_storage_path_write_access(auth, &storage.model, path, &state.db).await?;

    enforce_lock_for_write(
        storage.model.id,
        path,
        auth,
        &if_header_tokens(headers.get(&H_IF)),
    )?;

    storage
        .remove(&state.db, path)
        .await
        .map_err(|e| map_write_err(e, path))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---------------------------------------------------------------------------
// MKCOL
// ---------------------------------------------------------------------------

async fn mkcol_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    storage: &Storage,
    path: &str,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    if path.is_empty() {
        return Err(bad_request("Cannot MKCOL storage root"));
    }
    require_storage_path_write_access(auth, &storage.model, path, &state.db).await?;

    enforce_lock_for_write(
        storage.model.id,
        path,
        auth,
        &if_header_tokens(headers.get(&H_IF)),
    )?;

    if storage.entry_exists(path).await {
        return Err(conflict("A resource already exists at this path"));
    }

    storage
        .mkdir(&state.db, path)
        .await
        .map_err(|e| map_write_err(e, path))?;
    Ok(StatusCode::CREATED.into_response())
}

// ---------------------------------------------------------------------------
// COPY / MOVE
// ---------------------------------------------------------------------------

async fn copy_move_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    storage: &Storage,
    src: &str,
    headers: &HeaderMap,
    is_move: bool,
) -> Result<Response, ApiError> {
    if src.is_empty() {
        return Err(bad_request("Source path required"));
    }

    let dest_path = super::destination::parse(headers, storage.model.id)?;
    let dest_path = dest_path.as_str();

    // Authorize: MOVE removes the source, so it needs write there; COPY only
    // reads it. Both write the destination.
    if is_move {
        require_storage_path_write_access(auth, &storage.model, src, &state.db).await?;
    } else {
        require_storage_path_access(auth, &storage.model, src, &state.db).await?;
    }
    require_storage_path_write_access(auth, &storage.model, dest_path, &state.db).await?;

    // C4 Part B: enforce exclusive locks. MOVE removes the source, so it needs
    // a lock check on both src and dest; COPY only needs the dest check.
    let if_tokens = if_header_tokens(headers.get(&H_IF));
    if is_move {
        enforce_lock_for_write(storage.model.id, src, auth, &if_tokens)?;
    }
    enforce_lock_for_write(storage.model.id, dest_path, auth, &if_tokens)?;

    let overwrite = headers
        .get(&H_OVERWRITE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.eq_ignore_ascii_case("t") || s.eq_ignore_ascii_case("true"))
        .unwrap_or(true); // default Overwrite: T (RFC 4918 §9.8.3)
    let dest_exists = storage.entry_exists(dest_path).await;
    if dest_exists && !overwrite {
        return Err(conflict("Destination exists and Overwrite: F"));
    }

    // One transaction each: rows move with their ids (shares survive) or
    // copies carry the source's hash.
    if is_move {
        storage.rename(&state.db, src, dest_path, overwrite).await
    } else {
        storage.copy(&state.db, src, dest_path, overwrite).await
    }
    .map_err(|e| map_write_err(e, src))?;

    let status = if dest_exists {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    };
    Ok(status.into_response())
}

pub(super) fn parse_depth(headers: &HeaderMap) -> u8 {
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
    // refuses an explicit infinity (`propfind-finite-depth`).
}

// ---------------------------------------------------------------------------
// PROPPATCH
// ---------------------------------------------------------------------------

async fn proppatch_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    storage: &Storage,
    path: &str,
    _body: &Bytes,
) -> Result<Response, ApiError> {
    require_storage_path_access(auth, &storage.model, path, &state.db).await?;

    // We don't persist arbitrary dead properties — the filesystem is the
    // source of truth for the live ones we expose. Per RFC 4918 §15 we must
    // still return a 207 acknowledging the request.
    let resp = DavResponse {
        href: format!("/dav/storage/{}/{}", storage.model.id, path),
        props: vec![],
        status: Some(StatusCode::OK),
    };
    let (_, hdrs, xml) = multistatus(&[resp]);
    Ok((StatusCode::MULTI_STATUS, hdrs, xml).into_response())
}

// ---------------------------------------------------------------------------
// LOCK / UNLOCK
// ---------------------------------------------------------------------------

async fn lock_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    storage: &Storage,
    path: &str,
    trailing_slash: bool,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Response, ApiError> {
    require_storage_path_write_access(auth, &storage.model, path, &state.db).await?;

    // If the resource doesn't exist yet, create an empty one (a lock can
    // "create" a resource per RFC 4918 §8.10.4).
    if !storage.entry_exists(path).await {
        if trailing_slash {
            storage.mkdir(&state.db, path).await.map(|_| ())
        } else {
            storage.put_bytes(&state.db, path, b"").await.map(|_| ())
        }
        .map_err(|e| map_write_err(e, path))?;
    }

    let depth = parse_depth(headers);
    let timeout = parse_timeout(headers.get(&H_TIMEOUT));
    let owner = parse_lock_owner(body);
    let expires = std::time::SystemTime::now() + std::time::Duration::from_secs(timeout);

    let token = LockManager::lock(
        storage.model.id,
        path,
        owner.clone(),
        depth,
        timeout,
        auth.user.id,
    );

    // C4 Part C: persist the lock so it survives a restart. Best-effort.
    persist_lock(
        &state.db,
        storage.model.id,
        path,
        depth,
        &owner,
        auth.user.id,
        expires,
        &token,
    )
    .await;

    let lock_xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <D:prop xmlns:D=\"DAV:\">\
         <D:lockdiscovery><D:activelock>\
         <D:locktype><D:write/></D:locktype>\
         <D:lockscope><D:exclusive/></D:lockscope>\
         <D:depth>{}</D:depth>\
         <D:timeout>Second-{}</D:timeout>\
         <D:locktoken><D:href>{}</D:href></D:locktoken>\
         <D:lockroot><D:href>/dav/storage/{}/{}</D:href></D:lockroot>\
         </D:activelock></D:lockdiscovery></D:prop>",
        if depth == 255 { "infinity" } else { "0" },
        timeout,
        escape_html(&token),
        storage.model.id,
        path,
    );

    let mut hdrs = HeaderMap::new();
    hdrs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    hdrs.insert(H_LOCK_TOKEN, header_value(&format!("<{token}>"))?);
    Ok((StatusCode::OK, hdrs, lock_xml).into_response())
}

fn parse_lock_owner(body: &Bytes) -> String {
    // Minimal: grab text inside `<D:owner>...</D:owner>` (or unqualified
    // `<owner>`). Falls back to empty.
    let s = match std::str::from_utf8(body) {
        Ok(s) => s,
        Err(_) => return String::new(),
    };
    for tag in ["<D:owner>", "<owner>"] {
        if let Some(start) = s.find(tag) {
            let rest = &s[start + tag.len()..];
            let end_tag = tag.replace('<', "</");
            if let Some(end) = rest.find(&end_tag) {
                return rest[..end].trim().to_string();
            }
        }
    }
    String::new()
}

async fn unlock_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    storage_id: i32,
    path: &str,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let token = headers
        .get(&H_LOCK_TOKEN)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_string()
        })
        .ok_or_else(|| bad_request("Lock-Token header required"))?;

    // C4 Part A: only the lock owner (or an admin) may release the token.
    if LockManager::unlock(storage_id, path, &token, auth.user.id, auth.user.admin) {
        // C4 Part C: best-effort delete of the persisted durability row.
        delete_lock_async(&state.db, &token).await;
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(conflict("Lock token not found or already released"))
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Enforce WebDAV exclusive locks before a write mutation (C4 Part B).
///
/// Translates a blocking [`LockConflict`] into an `ApiError::Locked` (→ 423)
/// so handlers can use `?`. RFC 4918 §10.6 requires the lock token in the body.
fn enforce_lock_for_write(
    storage_id: i32,
    path: &str,
    auth: &Auth,
    if_header_tokens: &[String],
) -> Result<(), ApiError> {
    match check_lock_for_write(
        storage_id,
        path,
        auth.user.id,
        auth.user.admin,
        if_header_tokens,
    ) {
        Ok(()) => Ok(()),
        Err(conflict) => Err(ApiError::Locked {
            lock_token: conflict.lock.token,
        }),
    }
}

pub(super) fn map_io_to_api(e: std::io::Error, path: &str) -> ApiError {
    match e.kind() {
        std::io::ErrorKind::NotFound => not_found_msg(format!("Resource not found: {path}")),
        std::io::ErrorKind::PermissionDenied => internal(format!("Permission denied: {path}")),
        std::io::ErrorKind::InvalidInput => bad_request(format!("Invalid path: {path}")),
        std::io::ErrorKind::AlreadyExists => conflict(format!("Already exists: {path}")),
        _ => internal(e.to_string()),
    }
}

/// Map a failed write-path call (`Storage::put`/`mkdir`/`rename`/…).
pub(super) fn map_write_err(e: WriteError, path: &str) -> ApiError {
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
pub(super) fn escape_html(s: &str) -> String {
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
}
