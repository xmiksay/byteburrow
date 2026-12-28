//! Host-side reverse geocoding — the photo-location provider seam (#2).
//!
//! A photo's EXIF coordinates (`src/job/exif.rs`) say *where* it was taken in
//! numbers; this module resolves them into a human-readable place ("Pl. de la
//! Comédie, 1204 Genève, Switzerland") stored on `photo.place`.
//!
//! The provider is a **configurable URL template** (ADR-0007 external-service
//! pattern): `{lat}`, `{lng}` and `{key}` are substituted before the request.
//! The default template is the Google Maps Geocoding API format (the issue's
//! request); pointing `BYTEBURROW__REVERSE_GEOCODE_URL` at a self-hosted
//! Nominatim (`.../reverse?lat={lat}&lon={lng}&format=json`) needs no code
//! change because both response shapes are parsed.
//!
//! Failure policy: a lookup error is logged and `place` stays `NULL` — photo
//! location must never fail metadata extraction. Results are cached per
//! coordinate so burst imports from one spot (a holiday album) cost one call.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use secrecy::{ExposeSecret, SecretString};
use tracing::{info, warn};

use crate::config::Config;
use crate::entity::photo;

/// Coordinate cache key: coordinates rounded to ~11 m (4 decimal places).
/// Any two photos taken within that radius share a cache entry — good enough
/// for place names, which are far coarser.
fn cache_key(lat: f64, lon: f64) -> (i64, i64) {
    (
        (lat * 10_000.0).round() as i64,
        (lon * 10_000.0).round() as i64,
    )
}

/// Cache entry: the memoized place lookup for one coordinate key (`None`
/// memoizes a failure so an outage doesn't re-query every photo of the
/// same spot).
type PlaceCache = HashMap<(i64, i64), Option<String>>;

/// Process-wide place cache. (`OnceLock` because `HashMap::new()` is not a
/// const fn.)
fn place_cache() -> &'static Mutex<PlaceCache> {
    static CACHE: OnceLock<Mutex<PlaceCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Build the request URL from the configured template. Returns `None` when
/// geocoding is disabled: empty template, or a `{key}` placeholder with no
/// configured key (Google's API rejects keyless requests).
///
/// The result embeds the API key, so it is a `SecretString` too.
pub fn build_url(
    template: &str,
    api_key: &SecretString,
    lat: f64,
    lon: f64,
) -> Option<SecretString> {
    let api_key = api_key.expose_secret();
    if template.is_empty() {
        return None;
    }
    if template.contains("{key}") && api_key.is_empty() {
        return None;
    }
    Some(SecretString::from(
        template
            .replace("{lat}", &format!("{lat}"))
            .replace("{lng}", &format!("{lon}"))
            .replace("{key}", api_key),
    ))
}

/// Extract the place name from a provider response. Understands both shapes:
///
/// * Google Maps Geocoding: `{"results": [{"formatted_address": "..."}], ...}`
/// * Nominatim: `{"display_name": "...", ...}`
///
/// Returns `None` for anything else (empty result set, unexpected JSON) —
/// callers treat that as "no place", not an error.
pub fn parse_place(body: &serde_json::Value) -> Option<String> {
    // Google first: its `results` array with `formatted_address`. Each step
    // falls through (not `?`) so a body without the Google shape can still
    // match the Nominatim one below.
    let google = body
        .get("results")
        .and_then(|r| r.as_array())
        .and_then(|a| a.first())
        .and_then(|r| r.get("formatted_address"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    if let Some(place) = google {
        return Some(place.to_string());
    }

    // Nominatim / OpenStreetMap: flat `display_name`.
    body.get("display_name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Resolve coordinates to a place name through the configured provider.
/// Cache-first; the HTTP call runs on a blocking thread (`ureq` is sync)
/// so it never stalls a job-runner worker.
async fn lookup_place(config: &Config, lat: f64, lon: f64) -> Option<String> {
    let key = cache_key(lat, lon);
    if let Some(cached) = place_cache().lock().ok()?.get(&key) {
        return cached.clone();
    }

    let url = build_url(
        &config.reverse_geocode_url,
        &config.reverse_geocode_api_key,
        lat,
        lon,
    )?;
    let timeout = Duration::from_secs(config.reverse_geocode_timeout);

    let place = tokio::task::spawn_blocking(move || -> Option<String> {
        let agent = ureq::Agent::new_with_config(
            ureq::config::Config::builder()
                .timeout_global(Some(timeout))
                .build(),
        );
        let response = agent.get(url.expose_secret()).call().ok()?;
        let body: serde_json::Value = response.into_body().read_json().ok()?;
        parse_place(&body)
    })
    .await
    .ok()
    .flatten();

    if place.is_none() {
        warn!(lat, lon, "reverse geocode returned no place");
    }
    if let Ok(mut cache) = place_cache().lock() {
        cache.insert(key, place.clone());
    }
    place
}

/// Resolve and persist `photo.place` for one photo if it has coordinates and
/// no place yet. Sole job-side caller: the `geocode` task, queued by
/// `job::metadata::store` for metadata with coordinates. Takes the config explicitly so callers (and tests) can
/// inject their own provider settings.
pub(crate) async fn resolve_photo_place(
    db: &DatabaseConnection,
    hash: &[u8],
    config: &Config,
) -> anyhow::Result<()> {
    let Some(row) = photo::Entity::find_by_id(hash.to_vec()).one(db).await? else {
        return Ok(());
    };
    // Already labeled (or no GPS): nothing to do.
    if row.place.is_some() {
        return Ok(());
    }
    let (Some(lat), Some(lon)) = (row.latitude, row.longitude) else {
        return Ok(());
    };

    let Some(place) = lookup_place(config, lat, lon).await else {
        return Ok(());
    };

    let mut active: photo::ActiveModel = row.into();
    active.place = Set(Some(place.clone()));
    active.update(db).await?;
    info!(hash = %hex::encode(hash), place = %place, "photo location resolved");
    Ok(())
}

/// Backfill `photo.place` for up to `limit` photos that have coordinates but
/// no place yet. Returns how many were filled. Used by the CLI
/// `photo geocode` command (new photos get a queued `geocode` task).
pub async fn backfill_photo_places(
    db: &DatabaseConnection,
    limit: u64,
    config: &Config,
) -> anyhow::Result<u64> {
    let pending = photo::Entity::find()
        .filter(photo::Column::Place.is_null())
        .filter(photo::Column::Latitude.is_not_null())
        .filter(photo::Column::Longitude.is_not_null())
        .all(db)
        .await?;

    let mut filled = 0u64;
    for row in pending {
        if filled >= limit {
            break;
        }
        let lat = row.latitude.expect("filtered non-null");
        let lon = row.longitude.expect("filtered non-null");
        let Some(place) = lookup_place(config, lat, lon).await else {
            continue;
        };
        let mut active: photo::ActiveModel = row.into();
        active.place = Set(Some(place));
        active.update(db).await?;
        filled += 1;
    }
    Ok(filled)
}

#[cfg(test)]
mod tests;
