//! The HTTP side of the UPnP/DLNA server (ADR 0022): the device and
//! service descriptions, the SOAP control URLs, the (accept-and-ignore)
//! event subscriptions, the media files and the thumbnails. Read-only: no
//! route writes anything.

use std::sync::Arc;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};

use super::soap::{self, Fault, xml_type};
use super::{DlnaServer, control, description, media};

pub fn router(server: Arc<DlnaServer>) -> Router {
    Router::new()
        .route("/description.xml", get(device))
        .route("/scpd/ContentDirectory.xml", get(cds_scpd))
        .route("/scpd/ConnectionManager.xml", get(cm_scpd))
        .route("/ctl/ContentDirectory", post(cds_control))
        .route("/ctl/ConnectionManager", post(cm_control))
        .route("/evt/{service}", any(events))
        .route("/media/{id}", get(media::handler))
        .route("/thumbnail/{*rest}", get(thumbnail))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(DefaultBodyLimit::max(soap::MAX_BODY))
        .with_state(server)
}

fn xml(body: String) -> Response {
    ([(header::CONTENT_TYPE, xml_type())], body).into_response()
}

async fn device(State(server): State<Arc<DlnaServer>>) -> Response {
    xml(description::device(&server.name, server.uuid))
}

async fn cds_scpd() -> Response {
    xml(description::content_directory())
}

async fn cm_scpd() -> Response {
    xml(description::connection_manager())
}

/// `http://{Host}` when the request's `Host` is a plain host\[:port\], else
/// the announced address: URLs in answers point where the client already
/// reached the server.
fn base(server: &DlnaServer, headers: &HeaderMap) -> String {
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|h| {
            !h.is_empty()
                && h.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
        })
        .map_or_else(|| server.base.clone(), |h| format!("http://{h}"))
}

async fn cds_control(
    State(server): State<Arc<DlnaServer>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    match soap::parse(&body) {
        Some(action) => {
            control::content_directory(&server, &base(&server, &headers), &action).await
        }
        None => Fault::InvalidAction.into_response(),
    }
}

async fn cm_control(body: String) -> Response {
    match soap::parse(&body) {
        Some(action) => control::connection_manager(&action),
        None => Fault::InvalidAction.into_response(),
    }
}

/// `SUBSCRIBE`/`UNSUBSCRIBE` are accepted so control points that insist on
/// subscribing keep working; no event is ever sent (the tree is browsed,
/// not watched).
async fn events(Path(service): Path<String>, method: Method) -> Response {
    if !matches!(service.as_str(), "ContentDirectory" | "ConnectionManager") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match method.as_str() {
        "SUBSCRIBE" => {
            let sid = format!("uuid:{}", uuid::Uuid::new_v4());
            let mut res = StatusCode::OK.into_response();
            let h = res.headers_mut();
            if let Ok(sid) = HeaderValue::from_str(&sid) {
                h.insert("SID", sid);
            }
            h.insert("TIMEOUT", HeaderValue::from_static("Second-1800"));
            res
        }
        "UNSUBSCRIBE" => StatusCode::OK.into_response(),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn thumbnail(State(server): State<Arc<DlnaServer>>, Path(rest): Path<String>) -> Response {
    crate::web::thumbnail::serve(&server.thumbnail_dir, &rest).await
}
