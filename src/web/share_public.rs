//! Public share links `GET /s/{token}/[{*path}]` (ADR 0016 decision 5): a
//! directory is the plain server-rendered index (the storage index's
//! renderer — relative links, no JavaScript, works with Kodi and wget), a
//! file is its bytes with Range/ETag. A SPA view of public shares on its own
//! URL follows in #107.
//!
//! Token access is rate-limited per client IP (anti-guessing, router load).
//! Every response — errors and the limiter's 429 included — is plain text
//! for browsers, Kodi and wget, and carries `Cache-Control: no-cache`.

use crate::web::index::{browse, plain_error};
use crate::web::rate_limit::token_miss;
use crate::web::scope::Scope;
use crate::web::{AppState, rate_limit, safe_path};
use axum::{
    Router,
    extract::{OriginalUri, Path, State},
    http::{HeaderMap, HeaderValue, Method, header},
    middleware::{from_fn, map_response},
    response::{IntoResponse, Response},
    routing::get,
};
use std::collections::HashMap;
use std::sync::Arc;

/// `/s/{token}`, `/s/{token}/` and `/s/{token}/{*path}`.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/s/{token}", get(public_share_handler))
        .route("/s/{token}/", get(public_share_handler))
        .route("/s/{token}/{*path}", get(public_share_handler))
        .layer(from_fn(rate_limit::share_rate_limit))
        .layer(from_fn(safe_path::reject_unsafe_paths))
        .layer(map_response(public_response))
}

/// Outermost: a plain-text error (also the limiter's 429) and revalidation
/// on every use — the link may be revoked or its content changed.
async fn public_response(res: Response) -> Response {
    let mut res = plain_error(res);
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    res
}

async fn public_share_handler(
    Path(params): Path<HashMap<String, String>>,
    OriginalUri(uri): OriginalUri,
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let token = params.get("token").map(String::as_str).unwrap_or_default();
    let client = params.get("path").map(String::as_str).unwrap_or_default();
    match Scope::for_token(token, &state.db).await {
        Ok(scope) => browse(&state, &scope, client, uri.path(), &method, &headers)
            .await
            .into_response(),
        Err(e) => token_miss(e),
    }
}
