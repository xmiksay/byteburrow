//! `GET /api/photo/search` (#121): the keyword and colour filters across
//! the whole library — every date and the undated photos — paginated.

use super::{PhotoFilter, PhotoResponse, newest_first, photos_where};
use crate::auth::Auth;
use crate::entity::photo;
use crate::web::access::ContentAccess;
use crate::web::{ApiError, AppState, ErrorResponse, Page, Pagination};
use axum::{
    Json,
    extract::{Query, State},
};
use sea_orm::sea_query::Condition;
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serde::Serialize;
use std::sync::Arc;

const PHOTO_HASH: &str = r#""photo"."hash""#;

/// One page of a library search: the [`Page`] envelope plus `filtered`.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct PhotoSearchResponse {
    /// Photos on this page, newest first, undated last.
    pub items: Vec<PhotoResponse>,
    /// 1-based page number.
    pub page: u64,
    /// Page size used.
    pub per_page: u64,
    /// Matching photos across all pages (by SQL: a page may hold fewer —
    /// a photo reached only through a share is left out when it lies
    /// outside the share's root).
    pub total: u64,
    /// Pages at this `per_page` (at least 1).
    pub total_pages: u64,
    /// Whether a filter applied. `false` when neither a colour nor a
    /// keyword with a searchable word was given (e.g. only stopwords):
    /// `items` is then the whole library, and a client shows its unfiltered
    /// view instead.
    pub filtered: bool,
}

/// Search the photo library
/// GET /api/photo/search
#[utoipa::path(
    get,
    path = "/api/photo/search",
    tag = "photo",
    params(PhotoFilter, Pagination),
    responses(
        (status = 200, description = "Matching photos of every date, newest first, undated last", body = PhotoSearchResponse),
        (status = 400, description = "Unknown colour or keyword too long", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(crate) async fn search_photos(
    auth: Auth,
    Query(filter): Query<PhotoFilter>,
    Query(pagination): Query<Pagination>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<PhotoSearchResponse>, ApiError> {
    let wanted = filter.condition(&state.db).await?;
    let filtered = wanted.is_some();
    let mut access = ContentAccess::load(&auth, &state.db).await?;
    // Paginated in SQL over the photos some entry the caller reads carries;
    // a share-only hit must also resolve inside its share, so a page may
    // come back short of `per_page` (`total` is by SQL), as for faces.
    let mut find = newest_first(photo::Entity::find());
    if let Some(wanted) = wanted {
        find = find.filter(wanted);
    }
    if let Some(f) = access.hash_filter(PHOTO_HASH, false) {
        find = find.filter(f);
    }
    let paginator = find.paginate(&state.db, pagination.per_page());
    let total = paginator.num_items().await?;
    let page = paginator.fetch_page(pagination.page_index()).await?;
    let items = if page.is_empty() {
        Vec::new()
    } else {
        let hashes = page.into_iter().map(|p| p.hash);
        let on_page = Condition::all().add(photo::Column::Hash.is_in(hashes));
        photos_where(&mut access, &state.db, on_page, Condition::all()).await?
    };
    let Page {
        items,
        page,
        per_page,
        total,
        total_pages,
    } = Page::new(items, total, &pagination);
    Ok(Json(PhotoSearchResponse {
        items,
        page,
        per_page,
        total,
        total_pages,
        filtered,
    }))
}
