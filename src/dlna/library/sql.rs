//! The queries every container shares: media items and groups of them, both
//! always joined to a storage flagged `dlna` — nothing of another storage
//! can be listed (ADR 0022). Conditions are built here with bound values;
//! only constant SQL fragments are ever formatted in.

use chrono::{DateTime, Utc};
use sea_orm::{DatabaseConnection, DbBackend, DbErr, FromQueryResult, Statement, Value};
use uuid::Uuid;

/// `alias` holds a media file (image, audio or video; no playlist).
pub(super) fn media(alias: &str) -> String {
    let [image, audio, video] = [Family::Image, Family::Audio, Family::Video].map(|f| f.on(alias));
    format!("({image} OR ({audio}) OR ({video}))")
}

/// The base name of entry `e`.
pub(super) const NAME: &str = "regexp_replace(e.path, '^.*/', '')";

const FROM: &str = "FROM entry e JOIN storage s ON s.id = e.storage_id AND s.dlna \
     LEFT JOIN audio a ON a.hash = e.hash LEFT JOIN video v ON v.hash = e.hash \
     LEFT JOIN photo p ON p.hash = e.hash";

/// Content held by several exported entries is listed once in a library:
/// by its oldest entry of the library's family (`{family}` — the other
/// entries are restricted to it too, so both sides read only the family's
/// partial index, never the whole table).
fn first_of_hash(family: Family) -> String {
    let family = family.on("e2");
    format!(
        "NOT EXISTS (SELECT 1 FROM entry e2 \
         JOIN storage s2 ON s2.id = e2.storage_id AND s2.dlna \
         WHERE e2.hash = e.hash AND e2.entry_type = 'file' AND {family} AND e2.id < e.id)"
    )
}

const ITEM_COLUMNS: &str = "e.id, e.storage_id, e.parent_id, e.path, e.size, e.content_type, \
     e.hash, a.title, a.artist, a.album, a.genre, a.track, a.year, \
     COALESCE(a.duration_ms, v.duration_ms) AS duration_ms, v.width, v.height, \
     v.recorded_at, p.date AS photo_date, \
     EXISTS (SELECT 1 FROM thumbnail t WHERE t.hash = e.hash) AS has_thumbnail";

/// Which files a container lists: a condition over `e` (entry), `s`, `a`
/// (audio), `v` (video) and `p` (photo), with its bound values.
#[derive(Debug, Clone, Default)]
pub(super) struct Filter {
    cond: Vec<String>,
    values: Vec<Value>,
}

/// The media family a library lists.
#[derive(Debug, Clone, Copy)]
pub(super) enum Family {
    Image,
    Audio,
    Video,
}

impl Family {
    /// The family as a constant condition: literally the predicate of the
    /// family's partial `entry` indexes (migration 000011), which the
    /// planner can only match against constants, never a bound value.
    /// Playlists (`PLAYLIST_TYPES`) are typed audio or video but hold no
    /// media.
    fn condition(self) -> &'static str {
        match self {
            Self::Image => "e.content_type LIKE 'image/%'",
            Self::Audio => {
                "e.content_type LIKE 'audio/%' AND e.content_type NOT IN ('audio/mpegurl', \
                 'audio/x-mpegurl', 'audio/scpls', 'audio/x-scpls', 'audio/x-ms-wax')"
            }
            Self::Video => {
                "e.content_type LIKE 'video/%' AND e.content_type <> 'video/vnd.mpegurl'"
            }
        }
    }

    /// [`Self::condition`] over the entry alias `alias`.
    fn on(self, alias: &str) -> String {
        self.condition()
            .replace("e.content_type", &format!("{alias}.content_type"))
    }
}

impl Filter {
    /// Files of the library `family`, each content once.
    pub fn library(family: Family) -> Self {
        let mut f = Self::default();
        f.and(family.condition().to_string());
        f.and(first_of_hash(family));
        f
    }

    /// Media files of one folder (every entry, duplicates too).
    pub fn folder() -> Self {
        let mut f = Self::default();
        f.and(media("e"));
        f
    }

    /// A placeholder for `value`.
    pub fn bind(&mut self, value: impl Into<Value>) -> String {
        self.values.push(value.into());
        format!("${}", self.values.len())
    }

    pub fn and(&mut self, cond: String) {
        self.cond.push(cond);
    }

    /// `column = value`, or `column IS NULL` for no value (index-friendly,
    /// unlike `IS NOT DISTINCT FROM`).
    pub fn eq_or_null(&mut self, column: &str, value: &Option<String>) {
        let cond = match value {
            Some(v) => format!("{column} = {}", self.bind(v.clone())),
            None => format!("{column} IS NULL"),
        };
        self.and(cond);
    }

    fn sql(&self, select: &str, tail: &str) -> String {
        format!(
            "SELECT {select} {FROM} WHERE e.entry_type = 'file' AND {} {tail}",
            self.cond.join(" AND ")
        )
    }
}

/// One media file with what the DIDL-Lite item shows.
#[derive(Debug, Clone, FromQueryResult)]
pub(crate) struct ItemRow {
    pub id: Uuid,
    pub storage_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub path: String,
    pub size: i64,
    pub content_type: Option<String>,
    pub hash: Option<Vec<u8>>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub genre: Option<String>,
    pub track: Option<i32>,
    pub year: Option<i32>,
    pub duration_ms: Option<i64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub recorded_at: Option<DateTime<Utc>>,
    pub photo_date: Option<DateTime<Utc>>,
    pub has_thumbnail: bool,
}

/// The files of `filter` in `order`, `limit` of them from `start`.
pub(super) async fn items(
    db: &DatabaseConnection,
    filter: &Filter,
    order: &str,
    start: u64,
    limit: u64,
) -> Result<Vec<ItemRow>, DbErr> {
    let mut values = filter.values.clone();
    values.push(i64::try_from(limit).unwrap_or(i64::MAX).into());
    values.push(i64::try_from(start).unwrap_or(i64::MAX).into());
    let n = values.len();
    let sql = filter.sql(
        ITEM_COLUMNS,
        &format!("ORDER BY {order}, e.id LIMIT ${} OFFSET ${n}", n - 1),
    );
    ItemRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        values,
    ))
    .all(db)
    .await
}

/// How many files `filter` lists.
pub(super) async fn count(db: &DatabaseConnection, filter: &Filter) -> Result<u64, DbErr> {
    #[derive(FromQueryResult)]
    struct Count {
        n: i64,
    }
    let sql = filter.sql("count(*) AS n", "");
    let row = Count::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        filter.values.clone(),
    ))
    .one(db)
    .await?;
    Ok(row.map_or(0, |r| u64::try_from(r.n).unwrap_or(0)))
}

/// One value of a grouping (`key` `None` = no tag; `sub` the second key of
/// a two-key grouping) and how many children its container has.
#[derive(Debug, Clone, FromQueryResult)]
pub(super) struct Group {
    pub key: Option<String>,
    pub sub: Option<String>,
    pub n: i64,
}

/// The distinct values of `key` (a text expression) among the files of
/// `filter`, each with `children` (a count expression), in `order`.
pub(super) async fn groups(
    db: &DatabaseConnection,
    filter: &Filter,
    key: &str,
    children: &str,
    order: &str,
) -> Result<Vec<Group>, DbErr> {
    groups_by(db, filter, key, "NULL::text", children, order).await
}

/// [`groups`] by two text expressions, `key` and `sub`.
pub(super) async fn groups_by(
    db: &DatabaseConnection,
    filter: &Filter,
    key: &str,
    sub: &str,
    children: &str,
    order: &str,
) -> Result<Vec<Group>, DbErr> {
    let sql = filter.sql(
        &format!("{key} AS key, {sub} AS sub, {children} AS n"),
        &format!("GROUP BY 1, 2 ORDER BY {order}"),
    );
    Group::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        filter.values.clone(),
    ))
    .all(db)
    .await
}

/// The file `id` if it is a media file of an exported storage.
pub(super) async fn item(db: &DatabaseConnection, id: Uuid) -> Result<Option<ItemRow>, DbErr> {
    let mut filter = Filter::folder();
    let placeholder = filter.bind(id);
    filter.and(format!("e.id = {placeholder}"));
    Ok(items(db, &filter, "e.id", 0, 1).await?.pop())
}

#[cfg(test)]
mod tests;
