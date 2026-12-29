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
use std::sync::Arc;

const PHOTO_HASH: &str = r#""photo"."hash""#;

/// Search the photo library
/// GET /api/photo/search
#[utoipa::path(
    get,
    path = "/api/photo/search",
    tag = "photo",
    params(PhotoFilter, Pagination),
    responses(
        (status = 200, description = "Matching photos of every date, newest first, undated last", body = Page<PhotoResponse>),
        (status = 400, description = "Unknown colour or keyword too long", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(crate) async fn search_photos(
    auth: Auth,
    Query(filter): Query<PhotoFilter>,
    Query(pagination): Query<Pagination>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Page<PhotoResponse>>, ApiError> {
    let wanted = filter.condition()?;
    let mut access = ContentAccess::load(&auth, &state.db).await?;
    // Paginated in SQL over the photos some entry the caller reads carries;
    // a share-only hit must also resolve inside its share, so a page may
    // come back short of `per_page` (`total` is by SQL), as for faces.
    let mut find = newest_first(photo::Entity::find().filter(wanted));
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
    Ok(Json(Page::new(items, total, &pagination)))
}
