//! The WebDAV methods that read or change content: GET/HEAD, PUT, DELETE,
//! MKCOL, COPY/MOVE and PROPPATCH. Dispatch and OPTIONS are in `webdav.rs`,
//! LOCK/UNLOCK in `lock_methods.rs`.

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;

use crate::auth::Auth;
use crate::storage::{Storage, etag};
use crate::web::content::stat_response;
use crate::web::index::dav_listing;
use crate::web::{
    ApiError, AppState, bad_request, conflict, internal, require_storage_path_access,
    require_storage_path_write_access, storage_path_access,
};

use super::lock::if_header_tokens;
use super::lock_methods::enforce_lock_for_write;
use super::mount::DavMount;
use super::util::{DavResponse, multistatus};
use super::webdav::*;

// ---------------------------------------------------------------------------
// GET / HEAD
// ---------------------------------------------------------------------------

pub(super) async fn get_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    path: &str,
    trailing_slash: bool,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let storage = &mount.storage;
    let access = storage_path_access(auth, &storage.model, path, false, &state.db).await?;

    let stat = storage
        .stat_stored(&state.db, path)
        .await
        .map_err(|e| map_io_to_api(e, path))?;

    if stat.is_dir() {
        // A directory GET without trailing slash → redirect clients to add
        // one (RFC 4918 §8.3). Many clients rely on this to know the resource
        // is a collection.
        if !trailing_slash && path != mount.prefix() {
            return redirect_to_collection(mount, path);
        }
        return dav_listing(state, storage, path, &access).await;
    }

    // The shared read API response (Range, ETag, conditional GET; HEAD
    // carries no body).
    stat_response(storage, path, &stat, method, headers, false).await
}

pub(super) fn redirect_to_collection(mount: &DavMount, path: &str) -> Result<Response, ApiError> {
    // The path is user-controlled: the href percent-encodes it, so it is
    // always a valid header value (and a valid URL).
    let loc = mount.href(path, true);
    let mut headers = HeaderMap::new();
    headers.insert(header::LOCATION, header_value(&loc)?);
    Ok((StatusCode::MOVED_PERMANENTLY, headers, Body::empty()).into_response())
}

/// Build a header value from a computed string without panicking.
pub(super) fn header_value(s: &str) -> Result<HeaderValue, ApiError> {
    HeaderValue::from_str(s).map_err(|e| internal(format!("invalid header value: {e}")))
}

// ---------------------------------------------------------------------------
// PUT
// ---------------------------------------------------------------------------

pub(super) async fn put_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    path: &str,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let storage = &mount.storage;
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
    let etag = etag(row.size as u64, row.modified_at);

    Ok((
        StatusCode::CREATED,
        written_headers(mount, path, &etag)?,
        Body::empty(),
    )
        .into_response())
}

/// The headers of a successful upload: `ETag`, plus on the Nextcloud mount
/// the `OC-ETag` / `OC-FileId` its clients record (ADR 0017).
pub(crate) fn written_headers(
    mount: &DavMount,
    path: &str,
    etag: &str,
) -> Result<HeaderMap, ApiError> {
    let mut headers = HeaderMap::new();
    headers.insert(header::ETAG, header_value(etag)?);
    if mount.is_nextcloud() {
        let id = super::nc_props::oc_id(mount.storage.model.id, path);
        headers.insert("oc-etag", header_value(etag)?);
        headers.insert("oc-fileid", header_value(&id)?);
    }
    Ok(headers)
}

// ---------------------------------------------------------------------------
// DELETE
// ---------------------------------------------------------------------------

pub(super) async fn delete_handler(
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

pub(super) async fn mkcol_handler(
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

pub(super) async fn copy_move_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    src: &str,
    headers: &HeaderMap,
    is_move: bool,
) -> Result<Response, ApiError> {
    let storage = &mount.storage;
    if src.is_empty() {
        return Err(bad_request("Source path required"));
    }

    let dest_path = mount.destination(headers)?;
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

// ---------------------------------------------------------------------------
// PROPPATCH
// ---------------------------------------------------------------------------

pub(super) async fn proppatch_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    path: &str,
    _body: &Bytes,
) -> Result<Response, ApiError> {
    let storage = &mount.storage;
    require_storage_path_access(auth, &storage.model, path, &state.db).await?;

    // Named like PROPFIND names it: a collection's href ends in `/`.
    let stat = storage
        .stat_entry(path)
        .await
        .map_err(|e| map_io_to_api(e, path))?;

    // We don't persist arbitrary dead properties — the filesystem is the
    // source of truth for the live ones we expose. Per RFC 4918 §15 we must
    // still return a 207 acknowledging the request.
    let resp = DavResponse {
        status: Some(StatusCode::OK),
        ..DavResponse::at(mount, path, stat.is_dir())
    };
    let (_, hdrs, xml) = multistatus(&[resp]);
    Ok((StatusCode::MULTI_STATUS, hdrs, xml).into_response())
}
