//! Movies: the video files of the exported storages by name, and by the
//! year of their date — the container's creation time (`video.recorded_at`,
//! #99), else the file's modification time (ADR 0022).

use chrono::{NaiveDate, Utc};

use super::sql::{self, Family, Filter, NAME};
use super::{BrowseError, Ctx, Listing, Page, Result, grouped, library, page_of};
use crate::dlna::objects::ObjectId;

const DATE: &str = "COALESCE(v.recorded_at, e.modified_at)";

fn videos() -> Filter {
    Filter::library(Family::Video)
}

fn new_year(year: i32) -> Option<chrono::DateTime<Utc>> {
    Some(
        NaiveDate::from_ymd_opt(year, 1, 1)?
            .and_hms_opt(0, 0, 0)?
            .and_utc(),
    )
}

pub(super) async fn children(ctx: &Ctx<'_>, id: &ObjectId, page: Page) -> Result<Listing> {
    use ObjectId::*;
    match id {
        Movies => {
            let all = [MoviesAll, MoviesByDate];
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
        MoviesAll => page_of(ctx, id, &videos(), &format!("lower({NAME})"), page).await,
        MoviesByDate => {
            let year = format!("to_char({DATE} AT TIME ZONE 'UTC', 'YYYY')");
            let groups = sql::groups(ctx.db, &videos(), &year, "count(*)", "1 DESC").await?;
            Ok(grouped(id, groups, page, |y, _| {
                Some(MovieYear(crate::dlna::objects::year(&y?)?))
            }))
        }
        MovieYear(y) => {
            let (from, to) = new_year(*y)
                .zip(new_year(*y + 1))
                .ok_or(BrowseError::NoSuchObject)?;
            let mut f = videos();
            let (a, b) = (f.bind(from), f.bind(to));
            f.and(format!("{DATE} >= {a} AND {DATE} < {b}"));
            page_of(ctx, id, &f, &format!("{DATE}, lower({NAME})"), page).await
        }
        _ => Err(BrowseError::NoSuchObject),
    }
}
