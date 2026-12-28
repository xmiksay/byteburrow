//! The worker API (ADR 0010, #118): `/api/worker/ws` (control WebSocket),
//! `/api/worker/tasks/{id}/content` and `…/result` (data), all reachable
//! only with a worker token ([`WorkerAuth`]); and the admin management of
//! worker credentials at `/api/admin/workers` (`admin.rs`).

use std::sync::Arc;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    extract::FromRequestParts,
    http::request::Parts,
    routing::{get, post},
};

use crate::auth::{AuthError, client_ip, worker as core};
use crate::entity::worker;
use crate::web::AppState;

pub mod admin;
mod assign;
mod data;
pub mod hub;
mod thumbnails;
mod ws;

pub use hub::WorkerHub;

/// Routes, nested under `/api/worker`.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/ws", get(ws::ws_handler))
        .route("/tasks/{id}/content", get(data::content_handler))
        .route(
            "/tasks/{id}/result",
            post(data::result_handler).layer(DefaultBodyLimit::max(thumbnails::RESULT_BODY_LIMIT)),
        )
}

/// A request authenticated with a worker token — the only credential
/// `/api/worker/…` accepts (sessions, app passwords and share tokens are
/// rejected; failures count toward the per-IP limit, ADR 0013).
pub struct WorkerAuth(pub worker::Model);

impl FromRequestParts<Arc<AppState>> for WorkerAuth {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let ip = client_ip(parts).await;
        core::authenticate_header(parts, &state.db, ip.as_deref())
            .await
            .map(Self)
    }
}

/// The client address of a request (proxy headers honoured only with
/// `TRUST_FORWARDED_HEADERS`), for logging a worker connection.
pub(super) struct PeerIp(pub Option<String>);

impl FromRequestParts<Arc<AppState>> for PeerIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        _: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(client_ip(parts).await))
    }
}
