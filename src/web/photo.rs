//! The photo library: photos by the date they were taken, filtered by
//! keyword and dominant colour (#121) — per date bucket or, paginated,
//! across the whole library (`/search`) — scoped by [`ContentAccess`].

mod filter;
mod search;

pub use filter::{PhotoColor, PhotoFilter};
pub use search::PhotoSearchResponse;
pub(crate) use search::{__path_search_photos, search_photos};

use crate::auth::Auth;
use crate::entity::{entry, photo};
use crate::web::access::{ContentAccess, OnIoError};
use crate::web::{ApiError, AppState, ErrorResponse, bad_request};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use chrono::{NaiveDate, NaiveDateTime};
use sea_orm::sea_query::{Condition, NullOrdering, Order};
use sea_orm::{ColumnTrait, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect, Select};
use serde::Serialize;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct PhotoResponse {
    pub hash: String,
    /// Storage of the entry the photo is shown at — one the caller may
    /// change when they may change any (`can_write`).
    pub storage_id: Option<Uuid>,
    /// Storage path of that entry (`null` for an admin's photo no entry
    /// references).
    pub path: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    /// Human-readable location resolved from the EXIF coordinates by the
    /// reverse-geocoding provider seam (`crate::geo`, #2); `null` until a
    /// provider is configured / resolves it.
    pub place: Option<String>,
    /// When the photo was taken (EXIF `DateTimeOriginal`), RFC 3339 in UTC
    /// like every other API timestamp. Without an EXIF offset the civil time
    /// is stored as UTC, so the UTC wall clock is the camera's; the year /
    /// month / day listings bucket by UTC too.
    pub date: Option<chrono::DateTime<chrono::Utc>>,
    /// Keywords from the `analyze` op's LLM (#121, `meta.keywords`).
    pub keywords: Vec<String>,
    /// Up to three dominant colours, most frequent first (#121,
    /// `meta.custom.colors`).
    pub colors: Vec<PhotoColor>,
    /// Stored thumbnails exist (`/thumbnail/{hash}/{size}`, every size).
    pub has_thumbnail: bool,
    /// The caller may change what hangs on the photo — its tags (#112): an
    /// admin, or an entry carrying it in a storage the caller reaches whole
    /// or under a writable share root (and resolving inside it). Then
    /// `storage_id`/`path` name such an entry, the one to change tags at.
    pub can_write: bool,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(list_photos))
        .route("/search", get(search_photos))
        .route("/list/{year}", get(list_by_year))
        .route("/list/{year}/{month}", get(list_by_year_month))
        .route("/list/{year}/{month}/{day}", get(list_by_year_month_day))
}

/// The photos matching `date` and `filter` the caller reaches (#109).
async fn visible_photos(
    auth: &Auth,
    db: &sea_orm::DatabaseConnection,
    date: Condition,
    filter: &PhotoFilter,
) -> Result<Vec<PhotoResponse>, ApiError> {
    let wanted = filter.condition(db).await?.unwrap_or_else(Condition::all);
    let mut access = ContentAccess::load(auth, db).await?;
    photos_where(&mut access, db, date, wanted).await
}

/// Newest first, undated last; ties by hash.
fn newest_first(find: Select<photo::Entity>) -> Select<photo::Entity> {
    find.order_by_with_nulls(photo::Column::Date, Order::Desc, NullOrdering::Last)
        .order_by_asc(photo::Column::Hash)
}

/// The photos matching `which` and `wanted` that `access` reaches, newest
/// first, each with one entry the caller reaches (an admin also sees
/// photos no entry references), preferring one the caller may change. One
/// query joins photos to the entries the caller may read
/// ([`ContentAccess::entry_filter`]); share-only entries must also resolve
/// inside their share root (each root resolved once for the whole list; an
/// unreadable root is skipped, [`OnIoError::Skip`]).
async fn photos_where(
    access: &mut ContentAccess,
    db: &sea_orm::DatabaseConnection,
    which: Condition,
    wanted: Condition,
) -> Result<Vec<PhotoResponse>, ApiError> {
    let admin = matches!(access, ContentAccess::All);
    let on_hash = photo::Entity::belongs_to(entry::Entity)
        .from(photo::Column::Hash)
        .to(entry::Column::Hash)
        .into();
    let mut find = newest_first(
        photo::Entity::find()
            .join(JoinType::LeftJoin, on_hash)
            .filter(which)
            .filter(wanted),
    )
    .order_by_asc(entry::Column::StorageId)
    .order_by_asc(entry::Column::Path);
    if let Some(f) = access.entry_filter(false) {
        find = find.filter(f);
    }
    let rows = find.select_also(entry::Entity).all(db).await?;

    // Rows come grouped by photo (ordered by date, then hash).
    let mut grouped: Vec<(photo::Model, Vec<entry::Model>)> = Vec::new();
    for (p, e) in rows {
        match grouped.last_mut() {
            Some((last, entries)) if last.hash == p.hash => entries.extend(e),
            _ => grouped.push((p, e.into_iter().collect())),
        }
    }

    let hashes: Vec<Vec<u8>> = grouped.iter().map(|(p, _)| p.hash.clone()).collect();
    let with_thumbs = crate::storage::thumbnail::present(db, hashes.clone()).await?;
    let mut analyses = filter::analyses(db, hashes).await?;
    let mut out = Vec::with_capacity(grouped.len());
    for (p, entries) in grouped {
        let writable = access
            .first_reachable(&entries, true, OnIoError::Skip, db)
            .await?;
        let reached = match writable {
            Some(e) => Some(e),
            None => {
                access
                    .first_reachable(&entries, false, OnIoError::Skip, db)
                    .await?
            }
        };
        if reached.is_none() && !(entries.is_empty() && admin) {
            continue;
        }
        let analysis = analyses.remove(&p.hash).unwrap_or_default();
        out.push(PhotoResponse {
            has_thumbnail: with_thumbs.contains(&p.hash),
            hash: hex::encode(&p.hash),
            storage_id: reached.map(|e| e.storage_id),
            path: reached.map(|e| e.path.clone()),
            latitude: p.latitude,
            longitude: p.longitude,
            place: p.place,
            date: p.date,
            keywords: analysis.keywords,
            colors: analysis.colors,
            can_write: admin || writable.is_some(),
        });
    }
    Ok(out)
}

/// Photos taken in `[start, end)`.
fn taken_between(start: NaiveDateTime, end: NaiveDateTime) -> Condition {
    Condition::all()
        .add(photo::Column::Date.gte(start.and_utc()))
        .add(photo::Column::Date.lt(end.and_utc()))
}

/// Compute the inclusive-start / exclusive-end `NaiveDateTime` range covering
/// the given year (and optional month/day). Returns a bad-request error when
/// the date components are invalid.
fn date_range(
    year: i32,
    month: Option<u32>,
    day: Option<u32>,
) -> Result<(NaiveDateTime, NaiveDateTime), ApiError> {
    let start = NaiveDate::from_ymd_opt(year, month.unwrap_or(1), day.unwrap_or(1))
        .ok_or_else(|| bad_request("Invalid date"))?
        .and_hms_opt(0, 0, 0)
        .expect("midnight is always valid");

    // Exclusive end: next day for day scopes, first-of-next-month otherwise.
    let end = match (month, day) {
        (Some(m), Some(d)) => {
            NaiveDate::from_ymd_opt(year, m, d)
                .ok_or_else(|| bad_request("Invalid date"))?
                .and_hms_opt(0, 0, 0)
                .expect("midnight is always valid")
                + chrono::Duration::days(1)
        }
        (Some(12), _) => NaiveDate::from_ymd_opt(year + 1, 1, 1)
            .ok_or_else(|| bad_request("Invalid date"))?
            .and_hms_opt(0, 0, 0)
            .expect("midnight is always valid"),
        (Some(m), _) => NaiveDate::from_ymd_opt(year, m + 1, 1)
            .ok_or_else(|| bad_request("Invalid date"))?
            .and_hms_opt(0, 0, 0)
            .expect("midnight is always valid"),
        (None, _) => NaiveDate::from_ymd_opt(year + 1, 1, 1)
            .ok_or_else(|| bad_request("Invalid date"))?
            .and_hms_opt(0, 0, 0)
            .expect("midnight is always valid"),
    };

    Ok((start, end))
}

/// List all photos without a date
/// GET /api/photo
#[utoipa::path(
    get,
    path = "/api/photo",
    tag = "photo",
    params(PhotoFilter),
    responses(
        (status = 200, description = "List of photos", body = Vec<PhotoResponse>),
        (status = 400, description = "Unknown colour", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(crate) async fn list_photos(
    auth: Auth,
    Query(filter): Query<PhotoFilter>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<PhotoResponse>>, ApiError> {
    let undated = Condition::all().add(photo::Column::Date.is_null());
    Ok(Json(
        visible_photos(&auth, &state.db, undated, &filter).await?,
    ))
}

/// List photos by year
/// GET /api/photo/list/{year}
#[utoipa::path(
    get,
    path = "/api/photo/list/{year}",
    tag = "photo",
    params(("year" = i32, Path, description = "Year"), PhotoFilter),
    responses(
        (status = 200, description = "List of photos", body = Vec<PhotoResponse>),
        (status = 400, description = "Invalid year or colour", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(crate) async fn list_by_year(
    auth: Auth,
    Path(year): Path<i32>,
    Query(filter): Query<PhotoFilter>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<PhotoResponse>>, ApiError> {
    let (start, end) = date_range(year, None, None)?;

    let photos = visible_photos(&auth, &state.db, taken_between(start, end), &filter).await?;
    Ok(Json(photos))
}

/// List photos by year and month
/// GET /api/photo/list/{year}/{month}
#[utoipa::path(
    get,
    path = "/api/photo/list/{year}/{month}",
    tag = "photo",
    params(
        ("year" = i32, Path, description = "Year"),
        ("month" = u32, Path, description = "Month"),
        PhotoFilter,
    ),
    responses(
        (status = 200, description = "List of photos", body = Vec<PhotoResponse>),
        (status = 400, description = "Invalid year/month or colour", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(crate) async fn list_by_year_month(
    auth: Auth,
    Path((year, month)): Path<(i32, u32)>,
    Query(filter): Query<PhotoFilter>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<PhotoResponse>>, ApiError> {
    let (start, end) = date_range(year, Some(month), None)?;

    let photos = visible_photos(&auth, &state.db, taken_between(start, end), &filter).await?;
    Ok(Json(photos))
}

/// List photos by year, month, and day
/// GET /api/photo/list/{year}/{month}/{day}
#[utoipa::path(
    get,
    path = "/api/photo/list/{year}/{month}/{day}",
    tag = "photo",
    params(
        ("year" = i32, Path, description = "Year"),
        ("month" = u32, Path, description = "Month"),
        ("day" = u32, Path, description = "Day"),
        PhotoFilter,
    ),
    responses(
        (status = 200, description = "List of photos", body = Vec<PhotoResponse>),
        (status = 400, description = "Invalid date or colour", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(crate) async fn list_by_year_month_day(
    auth: Auth,
    Path((year, month, day)): Path<(i32, u32, u32)>,
    Query(filter): Query<PhotoFilter>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<PhotoResponse>>, ApiError> {
    let (start, end) = date_range(year, Some(month), Some(day))?;

    let photos = visible_photos(&auth, &state.db, taken_between(start, end), &filter).await?;
    Ok(Json(photos))
}
