//! Music: the audio files of the exported storages from their tags
//! (`audio`, #99) — by Artist → Album → tracks, by Album, by Genre and all
//! tracks. Artists and albums go by the album artist (the album artist tag,
//! else the track artist), so a compilation stays one album and two
//! artists' albums of one name stay two. Files without tags (not processed
//! yet, or untagged) are under *Unknown artist*, *Unknown album* and
//! *Unknown genre* (ADR 0022).

use super::sql::{self, Family, Filter, NAME};
use super::{BrowseError, Ctx, Listing, Page, Result, grouped, library, page_of};
use crate::dlna::objects::ObjectId;

/// Tracks of one album: by disc, track number, then title.
fn track_order() -> String {
    format!("a.disc NULLS LAST, a.track NULLS LAST, lower(COALESCE(a.title, {NAME}))")
}

fn audio() -> Filter {
    Filter::library(Family::Audio)
}

/// The artist an album and its tracks are listed under (indexed with the
/// album, migration 000011).
const ARTIST: &str = "COALESCE(a.album_artist, a.artist)";

/// The album artist an album of the Albums view is keyed by: none for the
/// unknown album, which is one whoever the artist.
const ALBUM_ARTIST: &str = "CASE WHEN a.album IS NULL THEN NULL \
     ELSE COALESCE(a.album_artist, a.artist) END";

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
            let order = format!("lower({ARTIST}) NULLS LAST");
            let groups = sql::groups(ctx.db, &audio(), ARTIST, ALBUMS, &order).await?;
            Ok(grouped(id, groups, page, |a, _| Some(Artist(a))))
        }
        Artist(a) => {
            let mut f = audio();
            f.eq_or_null(ARTIST, a);
            let order = "lower(a.album) NULLS LAST";
            let groups = sql::groups(ctx.db, &f, "a.album", "count(*)", order).await?;
            Ok(grouped(id, groups, page, |b, _| {
                Some(ArtistAlbum(a.clone(), b))
            }))
        }
        ArtistAlbum(a, b) => {
            let mut f = audio();
            f.eq_or_null(ARTIST, a);
            f.eq_or_null("a.album", b);
            page_of(ctx, id, &f, &track_order(), page).await
        }
        Albums => {
            let order = format!("lower(a.album) NULLS LAST, lower({ALBUM_ARTIST}) NULLS LAST");
            let groups = sql::groups_by(
                ctx.db,
                &audio(),
                "a.album",
                ALBUM_ARTIST,
                "count(*)",
                &order,
            )
            .await?;
            Ok(grouped(id, groups, page, |b, a| Some(Album(a, b))))
        }
        Album(a, b) => {
            let mut f = audio();
            f.eq_or_null("a.album", b);
            if b.is_some() {
                f.eq_or_null(ARTIST, a);
            }
            page_of(ctx, id, &f, &track_order(), page).await
        }
        Genres => {
            let order = "lower(a.genre) NULLS LAST";
            let groups = sql::groups(ctx.db, &audio(), "a.genre", "count(*)", order).await?;
            Ok(grouped(id, groups, page, |g, _| Some(Genre(g))))
        }
        Genre(g) => {
            let mut f = audio();
            f.eq_or_null("a.genre", g);
            let order = format!(
                "lower({ARTIST}) NULLS LAST, lower(a.album) NULLS LAST, {}",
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
