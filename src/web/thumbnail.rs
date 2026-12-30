//! The public thumbnail route `GET /thumbnail/{hash}/{size}` (ADR 0010
//! decision 8, #119): no login, outside `/api` and outside the share rate
//! limiter. The content hash is the capability — it is only ever learnt
//! from a listing the caller may read — so a thumbnail is cacheable for
//! good (`immutable`). The hash (64 lowercase hex) and the size are checked
//! before any filesystem access.

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use byteburrow_worker::api::THUMBNAIL_CONTENT_TYPE;
use tokio_util::io::ReaderStream;

use crate::storage::thumbnail::{get_thumbnail_path, is_hex_hash, parse_size};
use crate::web::{AppState, icons};

/// `/thumbnail/…` and `/icons/{name}`.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        // One catch-all (plus the bare prefix it does not match), so a
        // malformed path (none, extra segments, `..`) is a 400 here instead
        // of falling through to the SPA.
        .route("/thumbnail/{*rest}", get(thumbnail_handler))
        .route("/thumbnail", get(bad_request))
        .route("/thumbnail/", get(bad_request))
        .route("/icons/{name}", get(icons::icon_handler))
}

async fn thumbnail_handler(
    Path(rest): Path<String>,
    State(state): State<Arc<AppState>>,
) -> Response {
    serve(std::path::Path::new(&state.config.thumbnail_storage), &rest).await
}

/// The thumbnail `{hash}/{size}` (`rest`) from `dir` — this route's and the
/// UPnP/DLNA server's album art (ADR 0022).
pub async fn serve(dir: &std::path::Path, rest: &str) -> Response {
    let Some((hash, size)) = rest
        .split_once('/')
        .and_then(|(hash, size)| Some((hash, parse_size(size)?)))
        .filter(|(hash, _)| is_hex_hash(hash))
    else {
        return plain(StatusCode::BAD_REQUEST);
    };
    let path = get_thumbnail_path(dir, hash, size);
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return plain(StatusCode::NOT_FOUND);
        }
        Err(e) => {
            tracing::error!(hash, size, error = %e, "Failed to open thumbnail");
            return plain(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let len = file.metadata().await.map(|m| m.len()).ok();
    let mut res = Body::from_stream(ReaderStream::new(file)).into_response();
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(THUMBNAIL_CONTENT_TYPE),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    if let Some(len) = len {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    }
    res
}

async fn bad_request() -> Response {
    plain(StatusCode::BAD_REQUEST)
}

fn plain(status: StatusCode) -> Response {
    let text = format!(
        "{} {}",
        status.as_u16(),
        status.canonical_reason().unwrap_or_default()
    );
    (status, text).into_response()
}
