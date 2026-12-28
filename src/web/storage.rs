//! Storage CRUD, scan and hash triggers, content-addressed meta/thumbnail
//! lookups, and the `/api/storage` router. Entry and file handlers live in
//! `entries.rs` (served to owners, recipients and token holders through
//! `Scope`), share management in `shares.rs`, the browsable index in
//! `index.rs` (ADR 0016).

use uuid::Uuid;
mod crud;
mod lookup;
mod maintenance;

pub use crud::*;
pub use lookup::*;
pub use maintenance::*;

use crate::web::entries;
use crate::web::{ApiError, AppState, index, not_found_msg, safe_path, shares};
use axum::{
    Router,
    routing::{get, post, put},
};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Local helpers (DRY-1: map StorageWrapper errors preserving legacy messages)
// ---------------------------------------------------------------------------

/// Map a `StorageWrapper::find_by_id` DbErr to an ApiError, preserving the
/// legacy "Storage {id} not found" message for the RecordNotFound case (the
/// wrapper's own message is "Storage with id X not found").
pub(crate) fn storage_lookup_err(e: sea_orm::DbErr, storage_id: Uuid) -> ApiError {
    if matches!(e, sea_orm::DbErr::RecordNotFound(_)) {
        not_found_msg(format!("Storage {} not found", storage_id))
    } else {
        ApiError::Db(e)
    }
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

/// `/api/storage`: every route rejects `.`/`..`/control-char paths — in the
/// URL path and in `?path=` — up front (`safe_path`, ADR 0005).
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(list_storages_handler).post(create_storage_handler))
        .route(
            "/{id}",
            get(get_storage_handler)
                .put(update_storage_handler)
                .delete(delete_storage_handler),
        )
        .route(
            "/{id}/entries",
            get(entries::list_entries_handler)
                .post(entries::create_entry_handler)
                .patch(entries::rename_entry_handler)
                .delete(entries::remove_entry_handler),
        )
        .route(
            "/{id}/entries/tags",
            put(entries::update_entry_tags_handler),
        )
        .route(
            "/{id}/raw/{*path}",
            get(entries::get_raw_handler).put(entries::put_raw_handler),
        )
        .route("/{id}/index", get(index::storage_index_handler))
        .route("/{id}/index/", get(index::storage_index_handler))
        .route("/{id}/index/{*path}", get(index::storage_index_handler))
        .route(
            "/{id}/shares",
            get(shares::list_entry_shares_handler).post(shares::create_share_handler),
        )
        .route("/{id}/hash", post(trigger_hash_handler))
        .route("/{id}/scan", post(scan_storage_handler))
        .route("/thumbnail/{hash}/{size}", get(thumbnail_handler))
        .route("/meta/{hash}", get(get_meta_handler))
        .layer(axum::middleware::from_fn(safe_path::reject_unsafe_paths))
}
