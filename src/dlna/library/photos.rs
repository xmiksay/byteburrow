//! Photos: the images of the exported storages by year, then month, of
//! their EXIF date (`photo.date`, UTC like the photo API), newest first;
//! images without a dated `photo` row are *Undated* (ADR 0022).

use chrono::{DateTime, NaiveDate, Utc};

use super::sql::{self, Family, Filter, NAME};
use super::{BrowseError, Ctx, Listing, Page, Result, grouped, library, page_of};
use crate::dlna::objects::ObjectId;

const YEAR: &str = "to_char(p.date AT TIME ZONE 'UTC', 'YYYY')";
const MONTH: &str = "to_char(p.date AT TIME ZONE 'UTC', 'MM')";

fn dated() -> Filter {
    let mut f = Filter::library(Family::Image);
    f.and("p.date IS NOT NULL".into());
    f
}

/// `[from, to)` as a condition on `p.date`.
fn within(f: &mut Filter, from: DateTime<Utc>, to: DateTime<Utc>) {
    let (a, b) = (f.bind(from), f.bind(to));
    f.and(format!("p.date >= {a} AND p.date < {b}"));
}

fn start_of(year: i32, month: u32) -> Option<DateTime<Utc>> {
    let (year, month) = if month > 12 {
        (year + 1, 1)
    } else {
        (year, month)
    };
    Some(
        NaiveDate::from_ymd_opt(year, month, 1)?
            .and_hms_opt(0, 0, 0)?
            .and_utc(),
    )
}

pub(super) async fn children(ctx: &Ctx<'_>, id: &ObjectId, page: Page) -> Result<Listing> {
    match id {
        ObjectId::Photos => {
            let mut undated = Filter::library(Family::Image);
            undated.and("p.date IS NULL".into());
            let years = sql::groups(
                ctx.db,
                &dated(),
                YEAR,
                &format!("count(DISTINCT {MONTH})"),
                "1 DESC",
            )
            .await?;
            let mut listing = grouped(id, years, page, |y, _| {
                Some(ObjectId::PhotoYear(crate::dlna::objects::year(&y?)?))
            });
            let n_years = listing.total;
            listing.total += 1;
            if page.window(listing.total).contains(&(n_years as usize)) {
                let n = sql::count(ctx.db, &undated).await?;
                listing
                    .objects
                    .push(library(id, ObjectId::PhotosUndated, Some(n)));
            }
            Ok(listing)
        }
        ObjectId::PhotoYear(y) => {
            let mut f = dated();
            let (from, to) = (start_of(*y, 1), start_of(*y + 1, 1));
            within(
                &mut f,
                from.ok_or(BrowseError::NoSuchObject)?,
                to.ok_or(BrowseError::NoSuchObject)?,
            );
            let months = sql::groups(ctx.db, &f, MONTH, "count(*)", "1 DESC").await?;
            Ok(grouped(id, months, page, |m, _| {
                Some(ObjectId::PhotoMonth(*y, m?.parse().ok()?))
            }))
        }
        ObjectId::PhotoMonth(y, m) => {
            let mut f = dated();
            let (from, to) = (start_of(*y, *m), start_of(*y, *m + 1));
            within(
                &mut f,
                from.ok_or(BrowseError::NoSuchObject)?,
                to.ok_or(BrowseError::NoSuchObject)?,
            );
            page_of(ctx, id, &f, &format!("p.date, lower({NAME})"), page).await
        }
        ObjectId::PhotosUndated => {
            let mut f = Filter::library(Family::Image);
            f.and("p.date IS NULL".into());
            page_of(ctx, id, &f, &format!("lower({NAME})"), page).await
        }
        _ => Err(BrowseError::NoSuchObject),
    }
}
