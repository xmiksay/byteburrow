//! The root container and the folder tree of every exported storage:
//! directories first, then media files, each by name (ADR 0022).

use sea_orm::{
    ColumnTrait, DbBackend, EntityTrait, FromQueryResult, QueryFilter, QueryOrder, Statement,
};
use uuid::Uuid;

use super::sql::{self, Filter, NAME, media};
use super::{BrowseError, Ctx, FOLDER, Listing, Page, Result, container, items, library};
use crate::dlna::objects::ObjectId;
use crate::entity::{entry, storage};

/// The libraries listed before the storages in the root.
const LIBRARIES: [ObjectId; 3] = [ObjectId::Photos, ObjectId::Music, ObjectId::Movies];

/// The folder an entry lies in.
pub(super) fn parent_of(storage_id: Uuid, parent_id: Option<Uuid>) -> ObjectId {
    parent_id.map_or(ObjectId::Storage(storage_id), ObjectId::Dir)
}

async fn exported(ctx: &Ctx<'_>) -> Result<Vec<storage::Model>> {
    Ok(storage::Entity::find()
        .filter(storage::Column::Dlna.eq(true))
        .order_by_asc(storage::Column::Name)
        .order_by_asc(storage::Column::Id)
        .all(ctx.db)
        .await?)
}

/// The libraries, then every exported storage.
pub(super) async fn root(ctx: &Ctx<'_>, page: Page) -> Result<Listing> {
    let storages = exported(ctx).await?;
    let total = (LIBRARIES.len() + storages.len()) as u64;
    let mut objects = Vec::new();
    for i in page.window(total) {
        let object = match LIBRARIES.get(i) {
            Some(lib) => {
                let count = match lib {
                    ObjectId::Photos => super::photos::children(ctx, lib, Page::COUNT_ONLY).await,
                    ObjectId::Music => super::music::children(ctx, lib, Page::COUNT_ONLY).await,
                    _ => super::movies::children(ctx, lib, Page::COUNT_ONLY).await,
                };
                let n = count?.total;
                library(&ObjectId::Root, lib.clone(), Some(n))
            }
            None => {
                let s = &storages[i - LIBRARIES.len()];
                let id = ObjectId::Storage(s.id);
                let n = children(ctx, &id, Page::COUNT_ONLY).await?.total;
                container(&id, "0".into(), s.name.clone(), FOLDER, Some(n))
            }
        };
        objects.push(object);
    }
    Ok(Listing { objects, total })
}

/// The title of a storage or directory and its parent.
pub(super) async fn describe(ctx: &Ctx<'_>, id: &ObjectId) -> Result<(String, ObjectId)> {
    match id {
        ObjectId::Storage(s) => {
            let found = storage::Entity::find_by_id(*s)
                .filter(storage::Column::Dlna.eq(true))
                .one(ctx.db)
                .await?
                .ok_or(BrowseError::NoSuchObject)?;
            Ok((found.name, ObjectId::Root))
        }
        ObjectId::Dir(d) => {
            let dir = directory(ctx, *d).await?;
            let name = dir.path.rsplit('/').next().unwrap_or(&dir.path).to_string();
            Ok((name, parent_of(dir.storage_id, dir.parent_id)))
        }
        _ => Err(BrowseError::NoSuchObject),
    }
}

/// Directory `id` of an exported storage.
async fn directory(ctx: &Ctx<'_>, id: Uuid) -> Result<entry::Model> {
    let dir = entry::Entity::find_by_id(id)
        .filter(entry::Column::EntryType.eq(entry::EntryType::Directory))
        .one(ctx.db)
        .await?
        .ok_or(BrowseError::NoSuchObject)?;
    let flagged = storage::Entity::find_by_id(dir.storage_id)
        .filter(storage::Column::Dlna.eq(true))
        .one(ctx.db)
        .await?
        .is_some();
    if !flagged {
        return Err(BrowseError::NoSuchObject);
    }
    Ok(dir)
}

#[derive(FromQueryResult)]
struct Dir {
    id: Uuid,
    path: String,
    n: i64,
}

#[derive(FromQueryResult)]
struct Count {
    n: i64,
}

/// The subdirectories and media files of a storage root or a directory.
pub(super) async fn children(ctx: &Ctx<'_>, id: &ObjectId, page: Page) -> Result<Listing> {
    let mut files = Filter::folder();
    let (cond, value) = match id {
        ObjectId::Storage(s) => {
            describe(ctx, id).await?;
            ("e.storage_id = $1 AND e.parent_id IS NULL", *s)
        }
        ObjectId::Dir(d) => {
            directory(ctx, *d).await?;
            ("e.parent_id = $1", *d)
        }
        _ => return Err(BrowseError::NoSuchObject),
    };
    let placeholder = files.bind(value);
    files.and(cond.replace("$1", &placeholder));

    let dirs_from = format!(
        "FROM entry e JOIN storage s ON s.id = e.storage_id AND s.dlna \
         WHERE e.entry_type = 'directory' AND {cond}"
    );
    let dirs_total = Count::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!("SELECT count(*) AS n {dirs_from}"),
        [value.into()],
    ))
    .one(ctx.db)
    .await?
    .map_or(0, |c| u64::try_from(c.n).unwrap_or(0));
    let files_total = sql::count(ctx.db, &files).await?;
    let total = dirs_total + files_total;
    let window = page.window(total);
    let (start, end) = (window.start as u64, window.end as u64);

    let mut listing = Listing {
        objects: Vec::new(),
        total,
    };
    if start < dirs_total {
        let dirs = Dir::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "SELECT e.id, e.path, (SELECT count(*) FROM entry c WHERE c.parent_id = e.id \
                     AND (c.entry_type = 'directory' OR {})) AS n \
                 {dirs_from} ORDER BY lower({NAME}), e.path LIMIT $2 OFFSET $3",
                media("c")
            ),
            [
                value.into(),
                i64::try_from(end.min(dirs_total) - start)
                    .unwrap_or(0)
                    .into(),
                i64::try_from(start).unwrap_or(0).into(),
            ],
        ))
        .all(ctx.db)
        .await?;
        for d in dirs {
            let name = d.path.rsplit('/').next().unwrap_or(&d.path).to_string();
            let n = u64::try_from(d.n).ok();
            listing.objects.push(container(
                &ObjectId::Dir(d.id),
                id.to_string(),
                name,
                FOLDER,
                n,
            ));
        }
    }
    if end > dirs_total {
        let from = start.saturating_sub(dirs_total);
        let order = format!("lower({NAME}), e.path");
        let rows = sql::items(ctx.db, &files, &order, from, end - dirs_total - from).await?;
        listing.objects.extend(items(ctx, id, &rows, 0).objects);
    }
    Ok(listing)
}
