//! WebDAV LOCK / UNLOCK (RFC 4918 §9.10–9.11) and the lock check every write
//! method runs first. The lock table itself is in `lock.rs`.

use axum::{
    body::Bytes,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use uuid::Uuid;

use crate::auth::Auth;
use crate::web::{ApiError, AppState, bad_request, conflict, require_storage_path_write_access};

use super::lock::{
    LockManager, check_lock_for_write, delete_lock_async, parse_timeout, persist_lock,
};
use super::methods::header_value;
use super::mount::DavMount;
use super::webdav::{H_LOCK_TOKEN, H_TIMEOUT, escape_html, map_write_err, parse_depth};

pub(super) async fn lock_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    mount: &DavMount,
    path: &str,
    trailing_slash: bool,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Response, ApiError> {
    let storage = &mount.storage;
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
         <D:lockroot><D:href>{}</D:href></D:lockroot>\
         </D:activelock></D:lockdiscovery></D:prop>",
        if depth == 255 { "infinity" } else { "0" },
        timeout,
        escape_html(&token),
        escape_html(&mount.href(path, trailing_slash)),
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

pub(super) async fn unlock_handler(
    auth: &Auth,
    state: &Arc<AppState>,
    storage_id: Uuid,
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

/// Enforce WebDAV exclusive locks before a write mutation (C4 Part B).
///
/// Translates a blocking [`LockConflict`](super::lock::LockConflict) into an `ApiError::Locked` (→ 423)
/// so handlers can use `?`. RFC 4918 §10.6 requires the lock token in the body.
pub(crate) fn enforce_lock_for_write(
    storage_id: Uuid,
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
