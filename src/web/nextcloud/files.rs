//! The Nextcloud WebDAV files tree (ADR 0017): `/remote.php/dav/files/{user}/`
//! and the legacy `/remote.php/webdav/`. The top level is the virtual root
//! (`vroot`, read-only); everything below a top-level folder is handed to
//! the shared WebDAV handlers (`dav::dispatch_mount`) with that folder's
//! mount, so authorization (ADR 0005) and every write (ADR 0011) are the
//! gateway's.

use axum::{
    extract::{Path, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;

use super::auth::NcAuth;
use super::vroot;
use crate::web::dav::{ROOT_READ_ONLY, dispatch_mount, webdav::MAX_DAV_XML_BODY};
use crate::web::{ApiError, AppState, bad_request, forbidden, not_found_msg};

/// URL path of the legacy WebDAV root.
pub const LEGACY_ROOT: &str = "/remote.php/webdav";

/// The virtual root of `user` under `/remote.php/dav/files/`.
pub fn files_root(user: &str) -> String {
    format!("/remote.php/dav/files/{user}")
}

/// Methods refused at the top level (a write there would create, replace
/// or remove a top-level folder).
fn writes_top_level(method: &Method) -> bool {
    matches!(
        method.as_str(),
        "PUT" | "MKCOL" | "MOVE" | "DELETE" | "LOCK" | "PROPPATCH"
    )
}

/// `ANY /remote.php/dav/files/{user}[/]`.
pub async fn user_root(
    auth: NcAuth,
    State(state): State<Arc<AppState>>,
    Path(user): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    auth.require_user(&user)?;
    serve(&auth, &state, &files_root(&user), "", request).await
}

/// `ANY /remote.php/dav/files/{user}/{*path}`.
pub async fn user_path(
    auth: NcAuth,
    State(state): State<Arc<AppState>>,
    Path((user, path)): Path<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    auth.require_user(&user)?;
    serve(&auth, &state, &files_root(&user), &path, request).await
}

/// `ANY /remote.php/webdav[/]`.
pub async fn legacy_root(
    auth: NcAuth,
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Result<Response, ApiError> {
    serve(&auth, &state, LEGACY_ROOT, "", request).await
}

/// `ANY /remote.php/webdav/{*path}`.
pub async fn legacy_path(
    auth: NcAuth,
    State(state): State<Arc<AppState>>,
    Path(path): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    serve(&auth, &state, LEGACY_ROOT, &path, request).await
}

/// Serve `path` (decoded, below `user_root`).
async fn serve(
    auth: &NcAuth,
    state: &Arc<AppState>,
    user_root: &str,
    path: &str,
    request: Request,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    let method = parts.method;
    let path = path.trim_start_matches('/');
    let trailing_slash = path.ends_with('/');
    let path = path.trim_end_matches('/');

    if path.is_empty() {
        return match method.as_str() {
            "PROPFIND" => {
                let body = axum::body::to_bytes(body, MAX_DAV_XML_BODY)
                    .await
                    .map_err(|e| bad_request(format!("Request body unreadable: {e}")))?;
                vroot::propfind(&auth.0, state, user_root, &parts.headers, &body).await
            }
            "OPTIONS" => Ok(options()),
            "GET" | "HEAD" => Ok((StatusCode::OK, "ByteBurrow WebDAV root").into_response()),
            _ if writes_top_level(&method) => Err(forbidden(ROOT_READ_ONLY)),
            _ => Ok(StatusCode::METHOD_NOT_ALLOWED.into_response()),
        };
    }

    let (name, below) = path.split_once('/').unwrap_or((path, ""));
    let access = crate::web::access::ContentAccess::load(&auth.0, &state.db).await?;
    let mounts = vroot::mounts(&access, &state.db).await?;
    let found = mounts.iter().find(|m| m.name == name);
    if below.is_empty() && writes_top_level(&method) {
        // `MKCOL` of a folder that is there: "already exists", as for any
        // collection (a client creating each segment of its path reads 405
        // as success); every other top-level write is refused.
        if method.as_str() == "MKCOL" && found.is_some() {
            return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
        }
        return Err(forbidden(ROOT_READ_ONLY));
    }
    let Some(found) = found else {
        // Writing into a folder that is not there would create one at the
        // top level (the app's default `/InstantUpload`).
        return Err(if writes_top_level(&method) {
            forbidden(ROOT_READ_ONLY)
        } else {
            not_found_msg(format!("No such folder: {name}"))
        });
    };
    let mount = found.dav(user_root, &state.db);
    let mut storage_path = mount.storage_path(below);
    if trailing_slash {
        storage_path.push('/');
    }
    dispatch_mount(
        &auth.0,
        state,
        &mount,
        &storage_path,
        method,
        parts.headers,
        body,
    )
    .await
}

fn options() -> Response {
    let mut res = StatusCode::OK.into_response();
    let h = res.headers_mut();
    h.insert("dav", HeaderValue::from_static("1, 2"));
    h.insert(
        header::ALLOW,
        HeaderValue::from_static("OPTIONS, GET, HEAD, PROPFIND"),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_level_writes_are_the_mutating_methods() {
        for m in ["PUT", "MKCOL", "MOVE", "DELETE", "LOCK", "PROPPATCH"] {
            assert!(
                writes_top_level(&Method::from_bytes(m.as_bytes()).expect("m")),
                "{m}"
            );
        }
        for m in ["GET", "HEAD", "PROPFIND", "OPTIONS", "COPY"] {
            assert!(
                !writes_top_level(&Method::from_bytes(m.as_bytes()).expect("m")),
                "{m}"
            );
        }
    }

    #[test]
    fn roots_are_formed_from_the_user() {
        assert_eq!(files_root("alice"), "/remote.php/dav/files/alice");
    }
}
