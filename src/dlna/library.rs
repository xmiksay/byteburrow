//! What each ContentDirectory object is and holds (ADR 0022): the root, the
//! folder tree of every exported storage ([`folders`]) and the Photos
//! ([`photos`]), Music ([`music`]) and Movies ([`movies`]) libraries across
//! them. Every query joins a storage flagged `dlna` ([`sql`]).

mod folders;
mod movies;
mod music;
mod photos;
mod sql;

use sea_orm::{DatabaseConnection, DbErr};
use uuid::Uuid;

use super::didl::{Container, Item, Object};
use super::objects::ObjectId;
use sql::Group;
pub(crate) use sql::ItemRow;

/// What a browse needs besides the object: the database and the base URL
/// media links are made from (`http://host:port`, as the client reached
/// the server).
pub struct Ctx<'a> {
    pub db: &'a DatabaseConnection,
    pub base: &'a str,
    pub name: &'a str,
}

/// A window of children: `limit` of them from `start` (`limit` 0 = only the
/// total).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub start: u64,
    pub limit: u64,
}

impl Page {
    const COUNT_ONLY: Page = Page { start: 0, limit: 0 };

    /// The part of `0..total` this page covers.
    fn window(&self, total: u64) -> std::ops::Range<usize> {
        let start = self.start.min(total);
        let end = start.saturating_add(self.limit).min(total);
        start as usize..end as usize
    }
}

/// One page of children and how many there are in all.
#[derive(Debug, Default)]
pub struct Listing {
    pub objects: Vec<Object>,
    pub total: u64,
}

#[derive(Debug)]
pub enum BrowseError {
    NoSuchObject,
    Db(DbErr),
}

impl From<DbErr> for BrowseError {
    fn from(e: DbErr) -> Self {
        Self::Db(e)
    }
}

pub type Result<T> = std::result::Result<T, BrowseError>;

/// The media file `id` if it lies in an exported storage — the check of
/// every media URL.
pub(crate) async fn media_item(
    db: &DatabaseConnection,
    id: Uuid,
) -> std::result::Result<Option<ItemRow>, DbErr> {
    sql::item(db, id).await
}

/// Whether `id` exists however empty it is; a keyed library container (an
/// artist, a year, …) exists only while it holds something.
fn always_exists(id: &ObjectId) -> bool {
    use ObjectId::*;
    matches!(
        id,
        Root | Storage(_)
            | Dir(_)
            | Item(_)
            | Photos
            | PhotosUndated
            | Music
            | Artists
            | Albums
            | Genres
            | Tracks
            | Movies
            | MoviesAll
            | MoviesByDate
    )
}

/// The children of `id`.
pub async fn children(ctx: &Ctx<'_>, id: &ObjectId, page: Page) -> Result<Listing> {
    let listing = listing(ctx, id, page).await?;
    if listing.total == 0 && !always_exists(id) {
        return Err(BrowseError::NoSuchObject);
    }
    Ok(listing)
}

async fn listing(ctx: &Ctx<'_>, id: &ObjectId, page: Page) -> Result<Listing> {
    use ObjectId::*;
    match id {
        Root => folders::root(ctx, page).await,
        Storage(_) | Dir(_) => folders::children(ctx, id, page).await,
        // An item has no children, but it must exist.
        Item(entry) => match sql::item(ctx.db, *entry).await? {
            Some(_) => Ok(Listing::default()),
            None => Err(BrowseError::NoSuchObject),
        },
        Photos | PhotoYear(_) | PhotoMonth(..) | PhotosUndated => {
            photos::children(ctx, id, page).await
        }
        Music | Artists | Artist(_) | ArtistAlbum(..) | Albums | Album(..) | Genres | Genre(_)
        | Tracks => music::children(ctx, id, page).await,
        Movies | MoviesAll | MoviesByDate | MovieYear(_) => movies::children(ctx, id, page).await,
    }
}

/// The object `id` itself.
pub async fn metadata(ctx: &Ctx<'_>, id: &ObjectId) -> Result<Object> {
    use ObjectId::*;
    let (title, class, parent) = match id {
        Root => (ctx.name.to_string(), FOLDER, "-1".to_string()),
        Item(entry) => {
            let row = sql::item(ctx.db, *entry)
                .await?
                .ok_or(BrowseError::NoSuchObject)?;
            let parent = folders::parent_of(row.storage_id, row.parent_id);
            return Ok(item(ctx, &row, &parent.to_string()));
        }
        Storage(_) | Dir(_) => {
            let (title, parent) = folders::describe(ctx, id).await?;
            (title, FOLDER, parent.to_string())
        }
        _ => {
            let (title, class) = label(id);
            let parent = id.parent().map_or("-1".into(), |p| p.to_string());
            (title, class, parent)
        }
    };
    let total = children(ctx, id, Page::COUNT_ONLY).await?.total;
    Ok(container(id, parent, title, class, Some(total)))
}

const FOLDER: &str = "object.container.storageFolder";
const GENERIC: &str = "object.container";

/// The title and class of a library container.
fn label(id: &ObjectId) -> (String, &'static str) {
    use ObjectId::*;
    let unknown = |t: &Option<String>, what: &str| t.clone().unwrap_or_else(|| what.into());
    match id {
        Photos => ("Photos".into(), GENERIC),
        PhotoYear(y) | MovieYear(y) => (format!("{y:04}"), GENERIC),
        PhotoMonth(y, m) => (format!("{y:04}-{m:02}"), GENERIC),
        PhotosUndated => ("Undated".into(), GENERIC),
        Music => ("Music".into(), GENERIC),
        Artists => ("Artists".into(), GENERIC),
        Artist(a) => (
            unknown(a, "Unknown artist"),
            "object.container.person.musicArtist",
        ),
        ArtistAlbum(_, b) | Album(_, b) => (
            unknown(b, "Unknown album"),
            "object.container.album.musicAlbum",
        ),
        Albums => ("Albums".into(), GENERIC),
        Genres => ("Genres".into(), GENERIC),
        Genre(g) => (
            unknown(g, "Unknown genre"),
            "object.container.genre.musicGenre",
        ),
        Tracks => ("All tracks".into(), GENERIC),
        Movies => ("Movies".into(), GENERIC),
        MoviesAll => ("All movies".into(), GENERIC),
        MoviesByDate => ("By date".into(), GENERIC),
        Root | Storage(_) | Dir(_) | Item(_) => (String::new(), FOLDER),
    }
}

fn container(
    id: &ObjectId,
    parent: String,
    title: String,
    class: &'static str,
    child_count: Option<u64>,
) -> Object {
    Object::Container(Container {
        id: id.to_string(),
        parent,
        title,
        class,
        child_count,
    })
}

/// A library container child of `parent`. The fixed grouping containers
/// (Photos, Music, Movies and their views) are listed with no `childCount`
/// — optional in DIDL-Lite — because counting their children would run
/// every grouping's aggregation just to list them; their own
/// `BrowseMetadata` and `BrowseDirectChildren` still count exactly.
fn library(parent: &ObjectId, id: ObjectId, child_count: Option<u64>) -> Object {
    let (title, class) = label(&id);
    container(&id, parent.to_string(), title, class, child_count)
}

/// `groups` of `parent` as its `child` containers (`child` of a group's
/// `key` and `sub`), paged. A group `child` refuses is no container and is
/// not counted either, so the total is what paging can reach.
fn grouped(
    parent: &ObjectId,
    groups: Vec<Group>,
    page: Page,
    child: impl Fn(Option<String>, Option<String>) -> Option<ObjectId>,
) -> Listing {
    let children: Vec<(ObjectId, Option<u64>)> = groups
        .into_iter()
        .filter_map(|g| Some((child(g.key, g.sub)?, u64::try_from(g.n).ok())))
        .collect();
    let total = children.len() as u64;
    let window = page.window(total);
    let objects = children
        .into_iter()
        .skip(window.start)
        .take(window.len())
        .map(|(id, n)| library(parent, id, n))
        .collect();
    Listing { objects, total }
}

/// One page of the files of `filter` as items of `id`.
async fn page_of(
    ctx: &Ctx<'_>,
    id: &ObjectId,
    filter: &sql::Filter,
    order: &str,
    page: Page,
) -> Result<Listing> {
    let total = sql::count(ctx.db, filter).await?;
    if page.limit == 0 {
        return Ok(Listing {
            objects: Vec::new(),
            total,
        });
    }
    let rows = sql::items(ctx.db, filter, order, page.start, page.limit).await?;
    Ok(items(ctx, id, &rows, total))
}

/// `rows` as items of the container `parent`.
fn items(ctx: &Ctx<'_>, parent: &ObjectId, rows: &[ItemRow], total: u64) -> Listing {
    let parent = parent.to_string();
    Listing {
        objects: rows.iter().map(|r| item(ctx, r, &parent)).collect(),
        total,
    }
}

/// The DIDL-Lite item of `row`, a child of `parent`.
fn item(ctx: &Ctx<'_>, row: &ItemRow, parent: &str) -> Object {
    let mime = row.content_type.clone().unwrap_or_default();
    let name = row.path.rsplit('/').next().unwrap_or(&row.path).to_string();
    let (class, date) = match mime.split('/').next() {
        Some("audio") => (
            "object.item.audioItem.musicTrack",
            row.year.map(|y| format!("{y:04}-01-01")),
        ),
        Some("video") => ("object.item.videoItem", row.recorded_at.map(iso)),
        _ => ("object.item.imageItem.photo", row.photo_date.map(iso)),
    };
    let album_art = row
        .hash
        .as_ref()
        .filter(|_| row.has_thumbnail)
        .map(|h| format!("{}/thumbnail/{}/small", ctx.base, hex::encode(h)));
    Object::Item(Box::new(Item {
        id: ObjectId::Item(row.id).to_string(),
        parent: parent.to_string(),
        title: row.title.clone().unwrap_or(name),
        class,
        artist: row.artist.clone(),
        album: row.album.clone(),
        genre: row.genre.clone(),
        track: row.track,
        date,
        album_art,
        url: format!("{}/media/{}", ctx.base, row.id),
        mime,
        size: row.size,
        duration_ms: row.duration_ms,
        resolution: row.width.zip(row.height),
    }))
}

fn iso(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S").to_string()
}
