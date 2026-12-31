//! `GET`/`HEAD /media/{entry id}` (ADR 0022): a media file of an exported
//! storage, through the shared response builder (`web::content`: the read
//! API, `Range`, `ETag`, the stored content type), with the DLNA headers.
//! The id is opaque: anything but a media file of a storage flagged `dlna`
//! is a 404, and there is no path to traverse.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use super::DlnaServer;
use super::didl::features;
use super::library;
use crate::storage::Storage;
use crate::web::content;

const TRANSFER_MODE: &str = "transferMode.dlna.org";

/// The transfer mode to answer with: the file's own (`Streaming` for audio
/// and video, `Interactive` for images), or `Background` when asked for.
pub fn transfer_mode(requested: Option<&str>, mime: &str) -> &'static str {
    let own = if mime.starts_with("image/") {
        "Interactive"
    } else {
        "Streaming"
    };
    match requested.map(str::trim) {
        Some(m) if m.eq_ignore_ascii_case("Background") => "Background",
        _ => own,
    }
}

pub async fn handler(
    State(server): State<Arc<DlnaServer>>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Ok(id) = Uuid::parse_str(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let row = match library::media_item(&server.db, id).await {
        Ok(Some(row)) => row,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::error!(error = %e, "DLNA media lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let storage = match Storage::find_by_id(&server.db, row.storage_id).await {
        Ok(storage) => storage,
        Err(e) => {
            tracing::error!(error = %e, "DLNA media storage lookup failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let mime = row.content_type.unwrap_or_default();
    let mut res =
        match content::file_response(&server.db, &storage, &row.path, &method, &headers, false)
            .await
        {
            Ok(res) => res,
            Err(e) => return e.into_response(),
        };
    let requested = headers.get(TRANSFER_MODE).and_then(|v| v.to_str().ok());
    let out = res.headers_mut();
    out.insert(
        "contentFeatures.dlna.org",
        HeaderValue::from_static(features(&mime)),
    );
    out.insert(
        TRANSFER_MODE,
        HeaderValue::from_static(transfer_mode(requested, &mime)),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_modes_follow_the_file() {
        assert_eq!(transfer_mode(None, "video/mp4"), "Streaming");
        assert_eq!(transfer_mode(None, "image/jpeg"), "Interactive");
        assert_eq!(
            transfer_mode(Some("Interactive"), "audio/mpeg"),
            "Streaming"
        );
        assert_eq!(transfer_mode(Some("streaming"), "audio/mpeg"), "Streaming");
        assert_eq!(transfer_mode(Some("Background"), "image/png"), "Background");
    }
}
