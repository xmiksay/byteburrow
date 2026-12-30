//! Music: the audio files of the exported storages from their tags
//! (`audio`, #99) — by Artist → Album → tracks, by Album, by Genre and all
//! tracks. Files without tags (not processed yet, or untagged) are under
//! *Unknown artist*, *Unknown album* and *Unknown genre* (ADR 0022).

use super::sql::{self, Filter, NAME};
use super::{BrowseError, Ctx, Listing, Page, Result, grouped, library, page_of};
use crate::dlna::objects::ObjectId;

/// Tracks of one album: by disc, track number, then title.
fn track_order() -> String {
    format!("a.disc NULLS LAST, a.track NULLS LAST, lower(COALESCE(a.title, {NAME}))")
}

fn audio() -> Filter {
    Filter::library("audio/")
}

/// Albums of a grouping: distinct album names, the unknown one included.
const ALBUMS: &str = "count(DISTINCT a.album) + max(CASE WHEN a.album IS NULL THEN 1 ELSE 0 END)";

pub(super) async fn children(ctx: &Ctx<'_>, id: &ObjectId, page: Page) -> Result<Listing> {
    use ObjectId::*;
    match id {
        Music => {
            let all = [Artists, Albums, Genres, Tracks];
            let mut listing = Listing {
                objects: Vec::new(),
                total: all.len() as u64,
            };
            for i in page.window(listing.total) {
                let n = Box::pin(children(ctx, &all[i], Page::COUNT_ONLY))
                    .await?
                    .total;
                listing.objects.push(library(id, all[i].clone(), Some(n)));
            }
            Ok(listing)
        }
        Artists => {
            let order = "lower(a.artist) NULLS LAST";
            let groups = sql::groups(ctx.db, &audio(), "a.artist", ALBUMS, order).await?;
            Ok(grouped(id, groups, page, |a| Some(Artist(a))))
        }
        Artist(a) => {
            let mut f = audio();
            f.eq_or_null("a.artist", a);
            let order = "lower(a.album) NULLS LAST";
            let groups = sql::groups(ctx.db, &f, "a.album", "count(*)", order).await?;
            Ok(grouped(id, groups, page, |b| {
                Some(ArtistAlbum(a.clone(), b))
            }))
        }
        ArtistAlbum(a, b) => {
            let mut f = audio();
            f.eq_or_null("a.artist", a);
            f.eq_or_null("a.album", b);
            page_of(ctx, id, &f, &track_order(), page).await
        }
        Albums => {
            let order = "lower(a.album) NULLS LAST";
            let groups = sql::groups(ctx.db, &audio(), "a.album", "count(*)", order).await?;
            Ok(grouped(id, groups, page, |b| Some(Album(b))))
        }
        Album(b) => {
            let mut f = audio();
            f.eq_or_null("a.album", b);
            page_of(ctx, id, &f, &track_order(), page).await
        }
        Genres => {
            let order = "lower(a.genre) NULLS LAST";
            let groups = sql::groups(ctx.db, &audio(), "a.genre", "count(*)", order).await?;
            Ok(grouped(id, groups, page, |g| Some(Genre(g))))
        }
        Genre(g) => {
            let mut f = audio();
            f.eq_or_null("a.genre", g);
            let order = format!(
                "lower(a.artist) NULLS LAST, lower(a.album) NULLS LAST, {}",
                track_order()
            );
            page_of(ctx, id, &f, &order, page).await
        }
        Tracks => {
            let order = format!("lower(COALESCE(a.title, {NAME}))");
            page_of(ctx, id, &audio(), &order, page).await
        }
        _ => Err(BrowseError::NoSuchObject),
    }
}
