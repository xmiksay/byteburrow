//! Nextcloud-compatible endpoint for the Nextcloud Android app's photo and
//! video auto-upload (ADR 0017, #95): an access-method adapter over
//! `Storage` (ADR 0015) that speaks just enough of Nextcloud for the app —
//!
//! - discovery: `GET /status.php`, OCS `cloud/capabilities` and
//!   `cloud/user` (`ocs`);
//! - Login Flow v2, which issues a new app password per device
//!   (`login_flow`, `login_page`);
//! - WebDAV on a read-only virtual root listing the user's storages
//!   (`vroot`, `files`), served by the shared DAV handlers;
//! - chunked upload v2 streamed to disk on the target storage (`chunked`,
//!   `chunk_dir`, `chunk_list`).
//!
//! WebDAV, OCS `cloud/user` and uploads take Basic auth with an app
//! password only (`auth`). Every path — URL and `Destination` — passes the
//! ADR 0005 boundary check (`safe_path`).

pub mod auth;
pub mod chunk_dir;
mod chunk_list;
mod chunked;
mod files;
pub mod login_flow;
pub mod login_page;
mod ocs;
pub mod vroot;

use axum::{
    Router,
    routing::{any, get, post},
};
use std::sync::Arc;

use crate::web::AppState;

/// Every Nextcloud route. Merged at the top level: the app expects these
/// exact paths at the server root.
pub fn router() -> Router<Arc<AppState>> {
    // Axum's `{*path}` needs a non-empty segment, so each tree also routes
    // its root with and without the trailing slash.
    let dav = Router::new()
        .route("/remote.php/dav/files/{user}", any(files::user_root))
        .route("/remote.php/dav/files/{user}/", any(files::user_root))
        .route(
            "/remote.php/dav/files/{user}/{*path}",
            any(files::user_path),
        )
        .route("/remote.php/webdav", any(files::legacy_root))
        .route("/remote.php/webdav/", any(files::legacy_root))
        .route("/remote.php/webdav/{*path}", any(files::legacy_path))
        .route("/remote.php/dav/uploads/{user}/{id}", any(chunked::upload))
        .route("/remote.php/dav/uploads/{user}/{id}/", any(chunked::upload))
        .route(
            "/remote.php/dav/uploads/{user}/{id}/{*name}",
            any(chunked::upload_item),
        )
        .layer(axum::middleware::from_fn(
            crate::web::safe_path::reject_unsafe_paths,
        ));
    Router::new()
        .route("/status.php", get(ocs::status))
        .route("/ocs/{api}/cloud/capabilities", get(ocs::capabilities))
        .route("/ocs/{api}/cloud/user", get(ocs::user))
        .route("/index.php/core/wipe/check", post(ocs::wipe_check))
        .route("/index.php/login/v2", post(login_page::start))
        .route("/index.php/login/v2/poll", post(login_page::poll))
        .route(
            "/login/v2/flow/{token}",
            get(login_page::page).post(login_page::submit),
        )
        .route(
            "/index.php/login/v2/flow/{token}",
            get(login_page::page).post(login_page::submit),
        )
        .merge(dav)
}
