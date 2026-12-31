//! The HTTP side of the UPnP/DLNA server (ADR 0022): the device and
//! service descriptions, the SOAP control URLs, the (accept-and-ignore)
//! event subscriptions, the media files and the thumbnails. Read-only: no
//! route writes anything, and only LAN peers are served ([`lan_only`]).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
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
        .layer(middleware::from_fn(baseline_headers))
        .layer(middleware::from_fn(lan_only))
        .with_state(server)
}

/// The main app's `nosniff` and frame-deny baseline (`web::security`): a
/// DLNA page shares the browser's site with the SPA (cookies ignore the
/// port), so served media is never sniffed into something active or framed.
async fn baseline_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    res
}

/// The same rule as SSDP ([`super::ssdp_loop::is_lan`]): DLNA has no
/// authentication, so a peer outside the LAN (a forwarded port, a global
/// IPv6 address with no NAT in front) is refused, not left to the firewall.
/// The peer comes from `ConnectInfo`, which `serve` always provides; a
/// router served without it (in-process tests) is not filtered.
async fn lan_only(req: Request, next: Next) -> Response {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>();
    if let Some(ConnectInfo(peer)) = peer
        && !super::ssdp_loop::is_lan(peer.ip())
    {
        tracing::warn!(%peer, "DLNA request from outside the LAN refused");
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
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

/// `http://{Host}` when the request's `Host` is a plain host\[:port\] (the
/// listener's port added when it names none — some clients leave it out),
/// else the announced address: URLs in answers point where the client
/// already reached the server. An unbracketed IPv6 address (`fe80::1`)
/// cannot take a port, so it gets the announced address too.
fn base(server: &DlnaServer, headers: &HeaderMap) -> String {
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|h| {
            !h.is_empty()
                && h.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
                && (h.starts_with('[') || h.matches(':').count() <= 1)
        })
        .map_or_else(
            || server.base.clone(),
            |h| match has_port(h) {
                true => format!("http://{h}"),
                false => format!("http://{h}:{}", server.port),
            },
        )
}

/// Whether a `Host` value names a port (`[::1]` and `[::1]:80` are IPv6).
fn has_port(host: &str) -> bool {
    match host.rsplit_once(']') {
        Some((_, rest)) => rest.starts_with(':'),
        None => host.contains(':'),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_without_a_port_gets_the_listeners() {
        let server = DlnaServer::new(
            sea_orm::DatabaseConnection::default(),
            "x",
            "/nonexistent".into(),
            "192.168.1.2:8200".parse().unwrap(),
        );
        let base_of = |host: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(host).unwrap());
            base(&server, &headers)
        };
        assert_eq!(base_of("192.168.1.2"), "http://192.168.1.2:8200");
        assert_eq!(base_of("tv.lan:8200"), "http://tv.lan:8200");
        assert_eq!(base_of("[fe80::1]"), "http://[fe80::1]:8200");
        assert_eq!(base_of("[fe80::1]:8200"), "http://[fe80::1]:8200");
        assert_eq!(base_of("bad host"), "http://192.168.1.2:8200");
        assert_eq!(base_of("fe80::1"), "http://192.168.1.2:8200");
        assert_eq!(base_of("fe80::1:8200"), "http://192.168.1.2:8200");
    }
}
