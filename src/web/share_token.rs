//! The share-token JSON API `/api/share/…` (ADR 0016 decision 3): the token
//! rides in the `X-Share-Token` header (no cookie → no CSRF surface; never
//! logged). The routes reuse the `/api/storage/{id}/…` handlers of
//! `entries.rs` — `Scope` confines them to the share's subtree and keeps
//! paths share-relative, so the share's storage path is never revealed.
//! No UI uses this yet; the public SPA view follows in #107.

use crate::entity::entry;
use crate::web::scope::Scope;
use crate::web::{ApiError, AppState, ErrorResponse, entries, forbidden, rate_limit, safe_path};
use axum::{
    Json, Router,
    middleware::from_fn,
    routing::{get, put},
};
use std::sync::Arc;
use tracing::instrument;

/// `/api/share`: the share-token JSON API (token in `X-Share-Token`). The
/// same handlers as `/api/storage/{id}/…`, scoped to the share's subtree with
/// share-relative paths; rate-limited per IP (token access only).
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(share_info_handler))
        .route(
            "/entries",
            get(entries::list_entries_handler)
                .post(entries::create_entry_handler)
                .patch(entries::rename_entry_handler)
                .delete(entries::remove_entry_handler),
        )
        .route("/entries/tags", put(entries::update_entry_tags_handler))
        // `/raw` alone is the share root itself (a shared file).
        .route("/raw", get(entries::get_raw_handler))
        .route(
            "/raw/{*path}",
            get(entries::get_raw_handler).put(entries::put_raw_handler),
        )
        .layer(from_fn(rate_limit::share_rate_limit))
        .layer(from_fn(safe_path::reject_unsafe_paths))
}

/// What a share-token holder may know about its share: never the share's
/// storage path, id or storage.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct ShareInfoResponse {
    /// Basename of the shared entry.
    pub name: String,
    /// `File` or `Directory`.
    pub entry_type: entry::EntryType,
    pub can_write: bool,
    pub expires_at: Option<chrono::NaiveDateTime>,
}

/// Info about the caller's share token
/// GET /api/share (header `X-Share-Token`)
#[utoipa::path(
    get,
    path = "/api/share",
    tag = "share",
    params(("X-Share-Token" = String, Header, description = "Public share token")),
    responses(
        (status = 200, description = "Share info", body = ShareInfoResponse),
        (status = 404, description = "Share not found", body = ErrorResponse),
        (status = 410, description = "Share expired", body = ErrorResponse),
    )
)]
#[instrument(skip_all)]
pub(crate) async fn share_info_handler(scope: Scope) -> Result<Json<ShareInfoResponse>, ApiError> {
    let (share, entry_type) = scope
        .share()
        .ok_or_else(|| forbidden("A share token is required"))?;
    Ok(Json(ShareInfoResponse {
        name: scope.label().to_string(),
        entry_type,
        can_write: share.can_write,
        expires_at: share.expires_at,
    }))
}

/// OpenAPI for the `/api/share/…` routes, derived from the storage routes
/// they share handlers with: the storage `id` (and, for the share root, the
/// `path`) parameter dropped, the `X-Share-Token` header added.
pub struct ShareTokenPaths;

impl utoipa::Modify for ShareTokenPaths {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::path::{ParameterBuilder, ParameterIn};
        use utoipa::openapi::{ObjectBuilder, RefOr, Required, Type};

        const DERIVED: [(&str, &str, &[&str]); 4] = [
            ("/api/storage/{id}/entries", "/api/share/entries", &["id"]),
            (
                "/api/storage/{id}/entries/tags",
                "/api/share/entries/tags",
                &["id"],
            ),
            (
                "/api/storage/{id}/raw/{path}",
                "/api/share/raw/{path}",
                &["id"],
            ),
            (
                "/api/storage/{id}/raw/{path}",
                "/api/share/raw",
                &["id", "path"],
            ),
        ];
        for (from, to, dropped) in DERIVED {
            let Some(mut item) = openapi.paths.paths.get(from).cloned() else {
                continue;
            };
            if to == "/api/share/raw" {
                item.put = None;
            }
            let ops = [
                &mut item.get,
                &mut item.put,
                &mut item.post,
                &mut item.patch,
                &mut item.delete,
            ];
            for op in ops.into_iter().flatten() {
                let params = op.parameters.get_or_insert_with(Vec::new);
                params.retain(|p| !matches!(p, RefOr::T(p) if dropped.contains(&p.name.as_str())));
                params.insert(
                    0,
                    RefOr::T(
                        ParameterBuilder::new()
                            .name("X-Share-Token")
                            .parameter_in(ParameterIn::Header)
                            .required(Required::True)
                            .description(Some("Public share token"))
                            .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
                            .build(),
                    ),
                );
                let prefix = if dropped.len() > 1 {
                    "share_root"
                } else {
                    "share"
                };
                op.operation_id = op.operation_id.take().map(|id| format!("{prefix}_{id}"));
                op.security = None;
                op.tags = Some(vec!["share".to_string()]);
            }
            openapi.paths.paths.insert(to.to_string(), item);
        }
    }
}
