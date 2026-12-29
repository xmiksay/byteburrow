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
use std::time::{Duration, Instant};

use super::auth::NcAuth;
use super::chunk_dir::{self, Chunk};
use super::chunk_list;
use super::files::{LEGACY_ROOT, files_root};
use super::vroot::{self, VMount};
use crate::auth::Auth;
use crate::entity::storage;
use crate::storage::{Storage, WriteError, etag};
use crate::web::dav::lock::if_header_tokens;
use crate::web::dav::mount::split_virtual;
use crate::web::dav::webdav::{MAX_DAV_XML_BODY, map_write_err};
use crate::web::dav::{enforce_lock_for_write, written_headers};
use crate::web::{
    ApiError, AppState, bad_request, forbidden, internal, not_found_msg,
    require_storage_path_write_access, safe_path, write_roots,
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
            chunk_list::list(&auth.0, &state, &user, &id, &parts.headers, &body).await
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
        "PUT" => Err(bad_request(format!(
            "A chunk name is a number from 1 to {}",
            chunk_dir::MAX_CHUNKS
        ))),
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
    // Checked before the create, so concurrent MKCOLs may pass it together:
    // a few more pending uploads at worst, until the sweep.
    if chunk_dir::pending_others(&state.db, auth.user.id, id).await? >= chunk_dir::MAX_PENDING {
        let msg = format!(
            "{} uploads are already pending; finish or cancel one first",
            chunk_dir::MAX_PENDING
        );
        return Ok((StatusCode::INSUFFICIENT_STORAGE, msg).into_response());
    }
    let target = chunk_dir::dir_in(&mount.storage, auth.user.id, id);
    // A restarted upload of the same file to another storage: the old
    // chunks are of no use.
    for (_, dir) in chunk_dir::find(&state.db, auth.user.id, id).await? {
        if dir != target {
            remove_dir(&dir).await;
        }
    }
    let status = match tokio::fs::create_dir(&target).await {
        Ok(()) => StatusCode::CREATED,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // A resumed upload: fresh again, so the sweep below keeps it.
            if let Err(e) = chunk_dir::touch(&target).await {
                tracing::warn!(path = %target.display(), error = %e, "Failed to touch upload directory");
            }
            StatusCode::METHOD_NOT_ALLOWED
        }
        Err(e) => return Err(internal(format!("create upload directory: {e}"))),
    };
    maybe_sweep(state);
    Ok(status.into_response())
}

/// The upload directory and its storage: the one on the `Destination`'s
/// storage when the request names one, else wherever it is.
pub(super) async fn locate(
    auth: &Auth,
    state: &AppState,
    id: &str,
    dest: Option<&VMount>,
) -> Result<(storage::Model, std::path::PathBuf), ApiError> {
    if let Some(m) = dest {
        let dir = chunk_dir::dir_in(&m.storage, auth.user.id, id);
        if tokio::fs::metadata(&dir).await.is_ok_and(|m| m.is_dir()) {
            return Ok((m.storage.clone(), dir));
        }
    }
    chunk_dir::find(&state.db, auth.user.id, id)
        .await?
        .into_iter()
        .next()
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
    let (storage, dir) = locate(auth, state, id, dest.as_ref().map(|(m, _)| m)).await?;
    // `destination` checked the write access to its own storage; when the
    // chunks lie elsewhere (no Destination, or the upload lives on another
    // storage) the caller must still be able to write somewhere there, or a
    // revoked writable share would keep filling its disk.
    let checked = dest
        .as_ref()
        .is_some_and(|(m, _)| m.storage.id == storage.id);
    if !checked
        && write_roots(auth, &storage, &state.db)
            .await?
            .is_some_and(|r| r.is_empty())
    {
        return Err(forbidden("No write access to this upload's storage"));
    }
    if let Some(total) = total_length(headers)? {
        if total > max {
            return Err(too_large(max));
        }
        chunk_dir::set_total(&dir, total)
            .await
            .map_err(|e| internal(format!("record total length: {e}")))?;
    }
    let number: u64 = name
        .parse()
        .map_err(|_| bad_request("A chunk name is a number"))?;
    // A snapshot: concurrent chunk PUTs of one upload may together store
    // more than `max` (or a few more than `MAX_CHUNKS`) until the sweep; the
    // assembly refuses that total.
    let stored = read_chunks(&dir).await?;
    if !chunk_dir::admits(&stored, number) {
        let msg = format!("An upload holds at most {} chunks", chunk_dir::MAX_CHUNKS);
        return Ok((StatusCode::INSUFFICIENT_STORAGE, msg).into_response());
    }
    let others: u64 = stored
        .iter()
        .filter(|c| c.number != number)
        .map(|c| c.size)
        .sum();
    let limit = max.saturating_sub(others);
    match chunk_dir::write_chunk(&dir, name, body, limit).await {
        Ok(_) => Ok(StatusCode::CREATED.into_response()),
        Err(e) if e.kind() == std::io::ErrorKind::FileTooLarge => Err(too_large(max)),
        Err(e) => Err(internal(format!("write chunk: {e}"))),
    }
}

pub(super) async fn read_chunks(dir: &std::path::Path) -> Result<Vec<Chunk>, ApiError> {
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
    let (_, dir) = locate(auth, state, id, Some(&mount)).await?;
    let chunks = read_chunks(&dir).await?;
    if chunks.is_empty() {
        return Err(bad_request("The upload has no chunks"));
    }
    let sum: u64 = chunks.iter().map(|c| c.size).sum();
    let max = state.config.max_upload_bytes;
    if sum > max {
        return Err(too_large(max));
    }
    // Required: without it a missing chunk (a gap in the numbering) would
    // go unnoticed.
    let expected = match total_length(headers)? {
        Some(t) => t,
        None => chunk_dir::total(&dir)
            .await
            .ok_or_else(|| bad_request("OC-Total-Length required to assemble"))?,
    };
    if expected != sum {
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
    // The stream ends in an error unless it holds exactly `sum` bytes (a
    // chunk replaced meanwhile), and `put` then commits nothing.
    let row = match storage
        .put(&state.db, &dest, chunk_dir::concat(paths, sum), sum)
        .await
    {
        Ok(row) => row,
        Err(WriteError::Io(e)) if chunks_changed(&e) => {
            return Err(bad_request(format!(
                "The chunks changed during assembly: {e}"
            )));
        }
        Err(e) => return Err(map_write_err(e, &dest)),
    };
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

/// Whether the assembly failed because the chunks no longer hold the
/// checked total (`put` wraps the stream's own error).
fn chunks_changed(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{FileTooLarge, InvalidData};
    let inner = e.get_ref().and_then(|i| i.downcast_ref::<std::io::Error>());
    matches!(
        inner.map_or(e.kind(), |i| i.kind()),
        InvalidData | FileTooLarge
    )
}

async fn remove_dir(dir: &std::path::Path) {
    if let Err(e) = tokio::fs::remove_dir_all(dir).await {
        tracing::warn!(path = %dir.display(), error = %e, "Failed to remove upload directory");
    }
}

/// Sweep stale upload directories in the background, at most hourly
/// (triggered by `MKCOL`; `serve` sweeps once at startup and the storage
/// scan sweeps them too).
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
    chunk_dir::spawn_sweep(state.db.clone());
}
