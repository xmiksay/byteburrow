pub mod access;
pub mod app_password;
mod authz;
pub mod content;
pub mod dav;
mod db;
pub mod entries;
mod error;
pub mod face;
mod frontend;
pub mod ftp_drop;
pub mod group;
pub mod icons;
pub mod index;
mod meta;
pub mod nextcloud;
mod openapi;
mod pagination;
pub mod photo;
pub mod rate_limit;
pub mod request_id;
pub mod safe_path;
pub mod scope;
mod security;
pub mod share_by_id;
pub mod share_public;
pub mod share_token;
pub mod shares;
pub mod storage;
pub mod tag;
pub mod thumbnail;
pub mod user;
pub mod worker;
pub mod ws;

pub use authz::*;
pub use db::*;
pub use error::*;
pub use index::build_jinja;
pub use meta::{HealthResponse, VersionResponse, health_handler, version_handler};
pub use openapi::openapi_json;
pub use pagination::{Page, Pagination};
pub use security::security_headers;

use crate::config::Config;
use axum::{Router, middleware::from_fn, routing::get};
use minijinja::Environment;
use sea_orm::DatabaseConnection;
use std::sync::Arc;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

pub struct AppState {
    pub db: DatabaseConnection,
    pub config: Config,
    pub jinja: Environment<'static>,
    /// Signal to the inotify handler that watched entries changed and should
    /// be reloaded immediately (H12 — avoids up to a 60s delay before a newly
    /// watched directory is actually watched).
    pub notify_reload: Arc<tokio::sync::Notify>,
    /// Live worker connections (`/api/worker/ws`, #118).
    pub workers: Arc<worker::WorkerHub>,
}

pub async fn run(
    config: Config,
    db: DatabaseConnection,
    notify_reload: Arc<tokio::sync::Notify>,
) -> anyhow::Result<()> {
    use anyhow::Context;

    let jinja = build_jinja()?;
    let state = Arc::new(AppState {
        db,
        config: config.clone(),
        jinja,
        notify_reload: notify_reload.clone(),
        workers: Arc::default(),
    });

    let app = request_id::apply(
        routes()
            .layer(from_fn(security::csrf_guard))
            .layer(security::build_cors_layer(&config)),
    )
    // Outermost layer (last `.layer()`): decorates every response,
    // including errors short-circuited by CSRF/CORS, with the security
    // baseline (M2) — nosniff / frame-deny / no-referrer / CSP / HSTS.
    .layer(from_fn(security_headers))
    .with_state(state);

    let listener = tokio::net::TcpListener::bind(&config.server_addr)
        .await
        .with_context(|| format!("bind {}", config.server_addr))?;
    tracing::info!("Server listening on {}", config.server_addr);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .context("serve HTTP")
}

/// Every route of the server (API under `/api`, DAV, Swagger, SPA fallback),
/// before the CSRF / CORS / security-header layers that [`run`] adds.
pub fn routes() -> Router<Arc<AppState>> {
    let api_router = Router::new()
        .route("/health", get(health_handler))
        .route("/version", get(version_handler))
        .route("/ws", get(ws::ws_handler))
        .nest(
            "/user",
            user::router()
                .merge(app_password::router())
                .merge(ftp_drop::router()),
        )
        .nest("/group", group::router())
        .nest("/storage", storage::router())
        .nest("/shares", shares::router())
        .nest("/share", share_token::router())
        .nest("/tag", tag::router())
        .nest("/photo", photo::router())
        .nest("/face", face::router())
        .nest("/admin", worker::admin::router())
        // Worker tokens only (`worker::WorkerAuth`).
        .nest("/worker", worker::router())
        // An unknown `/api/…` route is a JSON 404, never the SPA's index.html.
        .fallback(|| async { not_found_msg("No such API route") });

    Router::new()
        .nest("/api", api_router)
        // DAV gateway mounts at /dav (not under /api) — WebDAV/CalDAV/CardDAV
        // clients expect a clean path root.
        .merge(dav::router())
        // Nextcloud-compatible surface for the mobile app (ADR 0017).
        .merge(nextcloud::router())
        // Public share links: the plain HTML index or file bytes (ADR 0016).
        .merge(share_public::router())
        // Public thumbnails by content hash and the file-type icons (#119).
        .merge(thumbnail::router())
        .merge(
            SwaggerUi::new("/api/docs/").url("/api/docs/openapi.json", openapi::ApiDoc::openapi()),
        )
        .fallback(get(frontend::frontend_handler))
}
