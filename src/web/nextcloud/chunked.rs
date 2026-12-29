//! Chunked upload v2 (ADR 0017) at `/remote.php/dav/uploads/{user}/{id}/`,
//! as the Android app drives it: `MKCOL` the upload with the final
//! `Destination`, `PROPFIND` it to resume, `PUT` numbered chunks (each with
//! `Destination` and `OC-Total-Length`), then `MOVE .file` to the
//! `Destination`. Chunks stream to disk in the upload directory on the
//! target storage (`chunk_dir`); `MOVE` checks the total length and streams
//! the concatenated chunks into `Storage::put` — the single write path
//! (ADR 0011), hashed while writing — then drops the directory.

use axum::{
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderName, StatusCode},
    response::{IntoResponse, Response},
};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use super::auth::NcAuth;
use super::chunk_dir::{self, Chunk};
use super::files::{LEGACY_ROOT, files_root};
use super::vroot::{self, VMount};
use crate::auth::Auth;
use crate::storage::{Storage, etag};
use crate::web::dav::lock::if_header_tokens;
use crate::web::dav::mount::split_virtual;
use crate::web::dav::util::{DavProp, DavResponse, PropFind, multistatus};
use crate::web::dav::webdav::{MAX_DAV_XML_BODY, map_write_err, parse_depth};
use crate::web::dav::{enforce_lock_for_write, written_headers};
use crate::web::{
    ApiError, AppState, bad_request, internal, not_found_msg, require_storage_path_write_access,
    safe_path,
};

const H_DESTINATION: HeaderName = HeaderName::from_static("destination");
const H_TOTAL_LENGTH: HeaderName = HeaderName::from_static("oc-total-length");

/// The marker the client `MOVE`s to assemble the upload.
const ASSEMBLE: &str = ".file";

/// `ANY /remote.php/dav/uploads/{user}/{id}[/]`: MKCOL, PROPFIND, DELETE.
pub async fn upload(
    auth: NcAuth,
    State(state): State<Arc<AppState>>,
    Path((user, id)): Path<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    auth.require_user(&user)?;
    if !chunk_dir::valid_id(&id) {
        return Err(bad_request("Invalid upload id"));
    }
    let (parts, body) = request.into_parts();
    match parts.method.as_str() {
        "MKCOL" => mkcol(&auth.0, &state, &user, &id, &parts.headers).await,
        "PROPFIND" => {
            let body = axum::body::to_bytes(body, MAX_DAV_XML_BODY)
                .await
                .map_err(|e| bad_request(format!("Request body unreadable: {e}")))?;
            list(&auth.0, &state, &user, &id, &parts.headers, &body).await
        }
        "DELETE" => {
            let found = chunk_dir::find(&state.db, auth.0.user.id, &id).await?;
            if found.is_empty() {
                return Err(not_found_msg("No such upload"));
            }
            for (_, dir) in found {
                remove_dir(&dir).await;
            }
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Ok(StatusCode::METHOD_NOT_ALLOWED.into_response()),
    }
}

/// `ANY /remote.php/dav/uploads/{user}/{id}/{*name}`: PUT a chunk, MOVE
/// `.file`.
pub async fn upload_item(
    auth: NcAuth,
    State(state): State<Arc<AppState>>,
    Path((user, id, name)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    auth.require_user(&user)?;
    if !chunk_dir::valid_id(&id) {
        return Err(bad_request("Invalid upload id"));
    }
    let (parts, body) = request.into_parts();
    let name = name.trim_matches('/');
    match parts.method.as_str() {
        "PUT" if chunk_dir::valid_chunk(name) => {
            put_chunk(&auth.0, &state, &user, &id, name, &parts.headers, body).await
        }
        "PUT" => Err(bad_request("A chunk name is a number")),
        "MOVE" if name == ASSEMBLE => assemble(&auth.0, &state, &user, &id, &parts.headers).await,
        _ => Ok(StatusCode::METHOD_NOT_ALLOWED.into_response()),
    }
}

/// The `Destination` header as a top-level folder and a storage path in
/// it; the caller must be allowed to write there. The top level itself is
/// refused (403).
async fn destination(
    auth: &Auth,
    state: &AppState,
    user: &str,
    headers: &HeaderMap,
) -> Result<Option<(VMount, String)>, ApiError> {
    let Some(raw) = headers.get(&H_DESTINATION) else {
        return Ok(None);
    };
    let path = safe_path::destination_path(raw.as_bytes())?;
    let user_root = files_root(user);
    let root = [user_root.as_str(), LEGACY_ROOT]
        .into_iter()
        .find(|r| {
            path.strip_prefix(r)
                .is_some_and(|t| t.is_empty() || t.starts_with('/'))
        })
        .ok_or_else(|| bad_request(format!("Destination must be under {user_root}/")))?;
    let (name, rest) = split_virtual(&path, root)?;
    let mounts = vroot::mounts(auth, &state.db).await?;
    let mount = mounts
        .into_iter()
        .find(|m| m.name == name)
        .ok_or_else(|| not_found_msg(format!("No such folder: {name}")))?;
    let dest = mount.dav(root).storage_path(rest);
    require_storage_path_write_access(auth, &mount.storage, &dest, &state.db).await?;
    Ok(Some((mount, dest)))
}

async fn mkcol(
    auth: &Auth,
    state: &Arc<AppState>,
    user: &str,
    id: &str,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let (mount, _) = destination(auth, state, user, headers)
        .await?
        .ok_or_else(|| bad_request("MKCOL of an upload needs a Destination header"))?;
    maybe_sweep(state);
    let target = chunk_dir::dir_in(&mount.storage, auth.user.id, id);
    // A restarted upload of the same file to another storage: the old
    // chunks are of no use.
    for (_, dir) in chunk_dir::find(&state.db, auth.user.id, id).await? {
        if dir != target {
            remove_dir(&dir).await;
        }
    }
    match tokio::fs::create_dir(&target).await {
        Ok(()) => Ok(StatusCode::CREATED.into_response()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Ok(StatusCode::METHOD_NOT_ALLOWED.into_response())
        }
        Err(e) => Err(internal(format!("create upload directory: {e}"))),
    }
}

/// The upload directory: the one on the `Destination`'s storage when the
/// request names one, else wherever it is.
async fn locate(
    auth: &Auth,
    state: &AppState,
    id: &str,
    dest: Option<&VMount>,
) -> Result<std::path::PathBuf, ApiError> {
    if let Some(m) = dest {
        let dir = chunk_dir::dir_in(&m.storage, auth.user.id, id);
        if tokio::fs::metadata(&dir).await.is_ok_and(|m| m.is_dir()) {
            return Ok(dir);
        }
    }
    chunk_dir::find(&state.db, auth.user.id, id)
        .await?
        .into_iter()
        .next()
        .map(|(_, dir)| dir)
        .ok_or_else(|| not_found_msg("No such upload; MKCOL it first"))
}

fn total_length(headers: &HeaderMap) -> Result<Option<u64>, ApiError> {
    headers
        .get(&H_TOTAL_LENGTH)
        .map(|v| {
            v.to_str()
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .ok_or_else(|| bad_request("Invalid OC-Total-Length"))
        })
        .transpose()
}

fn too_large(max: u64) -> ApiError {
    ApiError::TooLarge {
        msg: format!("upload exceeds {max} bytes"),
    }
}

async fn put_chunk(
    auth: &Auth,
    state: &Arc<AppState>,
    user: &str,
    id: &str,
    name: &str,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let max = state.config.max_upload_bytes;
    let dest = destination(auth, state, user, headers).await?;
    let dir = locate(auth, state, id, dest.as_ref().map(|(m, _)| m)).await?;
    if let Some(total) = total_length(headers)? {
        if total > max {
            return Err(too_large(max));
        }
        chunk_dir::set_total(&dir, total)
            .await
            .map_err(|e| internal(format!("record total length: {e}")))?;
    }
    let others: u64 = read_chunks(&dir)
        .await?
        .iter()
        .filter(|c| c.name != name)
        .map(|c| c.size)
        .sum();
    let limit = max.saturating_sub(others);
    match chunk_dir::write_chunk(&dir, name, body, limit).await {
        Ok(_) => Ok(StatusCode::CREATED.into_response()),
        Err(e) if e.kind() == std::io::ErrorKind::FileTooLarge => Err(too_large(max)),
        Err(e) => Err(internal(format!("write chunk: {e}"))),
    }
}

async fn read_chunks(dir: &std::path::Path) -> Result<Vec<Chunk>, ApiError> {
    chunk_dir::chunks(dir)
        .await
        .map_err(|e| internal(format!("list chunks: {e}")))
}

async fn assemble(
    auth: &Auth,
    state: &Arc<AppState>,
    user: &str,
    id: &str,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let (mount, dest) = destination(auth, state, user, headers)
        .await?
        .ok_or_else(|| bad_request("Destination header required"))?;
    let dir = locate(auth, state, id, Some(&mount)).await?;
    let chunks = read_chunks(&dir).await?;
    if chunks.is_empty() {
        return Err(bad_request("The upload has no chunks"));
    }
    let sum: u64 = chunks.iter().map(|c| c.size).sum();
    let max = state.config.max_upload_bytes;
    if sum > max {
        return Err(too_large(max));
    }
    let expected = match total_length(headers)? {
        Some(t) => Some(t),
        None => chunk_dir::total(&dir).await,
    };
    if let Some(expected) = expected
        && expected != sum
    {
        return Err(bad_request(format!(
            "OC-Total-Length is {expected} but the chunks hold {sum} bytes"
        )));
    }
    let storage = Storage::new(mount.storage.clone());
    enforce_lock_for_write(
        storage.model.id,
        &dest,
        auth,
        &if_header_tokens(headers.get("if")),
    )?;
    let existed = storage.entry_exists(&dest).await;
    let paths = chunks.into_iter().map(|c| c.path).collect();
    let row = storage
        .put(&state.db, &dest, chunk_dir::concat(paths), max)
        .await
        .map_err(|e| map_write_err(e, &dest))?;
    remove_dir(&dir).await;
    let tag = etag(row.size as u64, row.modified_at);
    let dav = mount.dav(&files_root(user));
    let status = if existed {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    };
    Ok((status, written_headers(&dav, &dest, &tag)?).into_response())
}

/// `PROPFIND` of an upload: the directory and its chunks (for resuming).
async fn list(
    auth: &Auth,
    state: &Arc<AppState>,
    user: &str,
    id: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Response, ApiError> {
    let dir = locate(auth, state, id, None).await?;
    let pf = PropFind::parse(body);
    let base = format!(
        "/remote.php/dav/uploads/{}/{}",
        crate::web::index::encode_segment(user),
        id
    );
    let modified = tokio::fs::metadata(&dir)
        .await
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut responses = vec![item(&pf, format!("{base}/"), true, 0, modified)];
    if parse_depth(headers) >= 1 {
        for c in read_chunks(&dir).await? {
            responses.push(item(
                &pf,
                format!("{base}/{}", c.name),
                false,
                c.size,
                c.modified,
            ));
        }
    }
    let (_, hdrs, xml) = multistatus(&responses);
    Ok((StatusCode::MULTI_STATUS, hdrs, xml).into_response())
}

fn item(pf: &PropFind, href: String, dir: bool, size: u64, modified: SystemTime) -> DavResponse {
    let modified: chrono::DateTime<chrono::Utc> = modified.into();
    let mut props = Vec::new();
    if pf.wants("resourcetype") {
        props.push(DavProp::raw(
            "resourcetype",
            if dir { "<D:collection/>" } else { "" },
        ));
    }
    if pf.wants("getcontentlength") {
        props.push(DavProp::text("getcontentlength", size.to_string()));
    }
    if pf.wants("getlastmodified") {
        let s = modified.format("%a, %d %b %Y %H:%M:%S GMT");
        props.push(DavProp::text("getlastmodified", s.to_string()));
    }
    if pf.wants("getetag") {
        props.push(DavProp::text("getetag", etag(size, modified)));
    }
    DavResponse {
        href,
        missing: pf.missing(&props),
        props,
        status: None,
    }
}

async fn remove_dir(dir: &std::path::Path) {
    if let Err(e) = tokio::fs::remove_dir_all(dir).await {
        tracing::warn!(path = %dir.display(), error = %e, "Failed to remove upload directory");
    }
}

/// Sweep stale upload directories in the background, at most hourly
/// (triggered by `MKCOL`, so only while uploads happen; the storage scan
/// sweeps them too).
fn maybe_sweep(state: &Arc<AppState>) {
    static LAST: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
    let mut last = LAST
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|t| t.elapsed() < Duration::from_secs(3600)) {
        return;
    }
    *last = Some(Instant::now());
    let db = state.db.clone();
    tokio::spawn(async move {
        if let Err(e) = chunk_dir::sweep_stale(&db, SystemTime::now()).await {
            tracing::warn!(error = %e, "Sweeping stale uploads failed");
        }
    });
}
