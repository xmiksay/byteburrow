//! EXIF extraction shared by core's fallback path and the worker's
//! `metadata` op (ADR 0010 amendment, #118): one parser, so both produce
//! identical results. Moved here from core's `job::exif` (issue #20).

use std::io::{BufRead, BufReader, Seek};
use std::path::Path;

use chrono::{FixedOffset, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};
use tracing::warn;

/// Key under which EXIF camera metadata is nested in `meta.custom`.
///
/// Identical to the key the (removed, issue #20) `exif-classifier` plugin
/// emitted, so rows written before the consolidation keep working unchanged.
pub const EXIF_CUSTOM_KEY: &str = "exif";

/// Largest serialized `custom` map core accepts from a worker.
pub const MAX_CUSTOM_BYTES: usize = 16 * 1024;

/// The `date_unix` range core accepts from a worker: years 1–9999, well
/// inside what both chrono and Postgres `timestamptz` hold.
pub const DATE_UNIX_RANGE: std::ops::RangeInclusive<i64> = -62_135_596_800..=253_402_300_799;

/// Longest ASCII value (make, model, software) kept, in bytes: even fully
/// `\u00XX`-escaped, the three stay well under [`MAX_CUSTOM_BYTES`].
const MAX_ASCII_BYTES: usize = 512;

/// A finite coordinate within ±`max` degrees.
fn coord_ok(v: f64, max: f64) -> bool {
    v.is_finite() && v.abs() <= max
}

/// What EXIF extraction yields for one image: the structured `photo` fields
/// plus the `meta.custom` keys (camera metadata under [`EXIF_CUSTOM_KEY`]).
/// It is also the worker's `metadata` result on the wire.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExifMetadata {
    #[serde(default)]
    pub custom: serde_json::Map<String, serde_json::Value>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub date_unix: Option<i64>,
}

impl ExifMetadata {
    /// Check a result received from a worker before core stores it: only the
    /// [`EXIF_CUSTOM_KEY`] object in `custom`, bounded in size, coordinates
    /// in range and finite, the date within [`DATE_UNIX_RANGE`].
    pub fn validate(&self) -> Result<(), String> {
        if let Some(key) = self.custom.keys().find(|k| *k != EXIF_CUSTOM_KEY) {
            return Err(format!("unexpected custom key {key:?}"));
        }
        if let Some(v) = self.custom.get(EXIF_CUSTOM_KEY)
            && !v.is_object()
        {
            return Err("custom.exif must be an object".into());
        }
        let size = serde_json::to_vec(&self.custom).map_or(usize::MAX, |v| v.len());
        if size > MAX_CUSTOM_BYTES {
            return Err(format!("custom is {size} bytes (max {MAX_CUSTOM_BYTES})"));
        }
        let in_range = |v: Option<f64>, max: f64| v.is_none_or(|v| coord_ok(v, max));
        if !in_range(self.latitude, 90.0) || !in_range(self.longitude, 180.0) {
            return Err("coordinates out of range".into());
        }
        if self
            .date_unix
            .is_some_and(|d| !DATE_UNIX_RANGE.contains(&d))
        {
            return Err("date_unix out of range".into());
        }
        Ok(())
    }
}

/// EXIF of the file at `full_path` (core's fallback path). Unreadable files
/// and images without (parseable) EXIF yield an empty result rather than an
/// error.
pub fn extract_exif(full_path: &Path) -> ExifMetadata {
    let file = match std::fs::File::open(full_path) {
        Ok(f) => f,
        Err(e) => {
            warn!(error = %e, "Failed to open file for EXIF");
            return ExifMetadata::default();
        }
    };
    try_extract(&mut BufReader::new(file)).unwrap_or_else(|e| {
        // Not an error — many images simply carry no (or unparseable) EXIF.
        warn!(error = %e, "Failed to parse EXIF data");
        ExifMetadata::default()
    })
}

/// EXIF of an image container read from `reader`. An error means no
/// (complete) EXIF block was found — the worker uses it to decide whether a
/// truncated head of the file was enough.
pub fn try_extract<R: BufRead + Seek>(reader: &mut R) -> Result<ExifMetadata, exif::Error> {
    exif::Reader::new()
        .read_from_container(reader)
        .map(|data| parse_exif(&data))
}

/// Pure field extraction from already-parsed EXIF data — split from the file
/// I/O above so tests can drive it with in-memory fixtures.
///
/// Malformed values are dropped (coordinates out of range, dates outside
/// [`DATE_UNIX_RANGE`]) or truncated (ASCII fields), so every result passes
/// [`ExifMetadata::validate`]: core's fallback and the worker store the same.
fn parse_exif(exif_data: &exif::Exif) -> ExifMetadata {
    // GPS. Each coordinate is extracted independently: a file with only one
    // of the two tags still yields the one it has.
    let latitude = extract_gps_coord(exif_data, exif::Tag::GPSLatitude, exif::Tag::GPSLatitudeRef)
        .filter(|v| coord_ok(*v, 90.0));
    let longitude = extract_gps_coord(
        exif_data,
        exif::Tag::GPSLongitude,
        exif::Tag::GPSLongitudeRef,
    )
    .filter(|v| coord_ok(*v, 180.0));

    // Date. EXIF `DateTimeOriginal` carries no zone; `OffsetTimeOriginal`
    // (0x9011), when present, supplies it. Without it the civil time is
    // interpreted as UTC.
    let date_unix = get_ascii_bytes(exif_data, exif::Tag::DateTimeOriginal)
        .and_then(|bytes| exif::DateTime::from_ascii(bytes).ok())
        .map(|mut dt| {
            if let Some(off_bytes) = get_ascii_bytes(exif_data, exif::Tag::OffsetTimeOriginal) {
                let _ = dt.parse_offset(off_bytes);
            }
            dt
        })
        .and_then(|dt| datetime_to_unix(&dt))
        .filter(|d| DATE_UNIX_RANGE.contains(d));

    // Camera metadata, nested under custom["exif"].
    let mut exif_map = serde_json::Map::new();
    if let Some(val) = get_ascii_str(exif_data, exif::Tag::Make) {
        exif_map.insert("make".into(), truncated(val).into());
    }
    if let Some(val) = get_ascii_str(exif_data, exif::Tag::Model) {
        exif_map.insert("model".into(), truncated(val).into());
    }
    if let Some(val) = get_ascii_str(exif_data, exif::Tag::Software) {
        exif_map.insert("software".into(), truncated(val).into());
    }
    if let Some(val) = get_rational_field(exif_data, exif::Tag::FocalLength) {
        exif_map.insert("focal_length".into(), val.into());
    }
    if let Some(val) = get_rational_field(exif_data, exif::Tag::FNumber) {
        exif_map.insert("f_number".into(), val.into());
    }
    if let Some(val) = get_uint_field(exif_data, exif::Tag::ISOSpeed) {
        exif_map.insert("iso".into(), val.into());
    }
    if let Some(val) = get_uint_field(exif_data, exif::Tag::PixelXDimension) {
        exif_map.insert("width".into(), val.into());
    }
    if let Some(val) = get_uint_field(exif_data, exif::Tag::PixelYDimension) {
        exif_map.insert("height".into(), val.into());
    }
    if let Some(val) = get_uint_field(exif_data, exif::Tag::Orientation) {
        exif_map.insert("orientation".into(), val.into());
    }
    // Mirror the structured fields so custom["exif"] is self-contained for
    // consumers that read the JSON map instead of the photo row.
    if let Some(lat) = latitude {
        exif_map.insert("latitude".into(), lat.into());
    }
    if let Some(lon) = longitude {
        exif_map.insert("longitude".into(), lon.into());
    }
    if let Some(ts) = date_unix {
        exif_map.insert("date_unix".into(), ts.into());
    }

    let mut custom = serde_json::Map::new();
    if !exif_map.is_empty() {
        custom.insert(
            EXIF_CUSTOM_KEY.to_string(),
            serde_json::Value::Object(exif_map),
        );
    }

    ExifMetadata {
        custom,
        latitude,
        longitude,
        date_unix,
    }
}

/// Convert a parsed EXIF datetime to a Unix timestamp (seconds).
///
/// EXIF `DateTimeOriginal` has no timezone; when `OffsetTimeOriginal` supplied
/// one it is applied, otherwise the civil time is interpreted as UTC. Rejects
/// impossible dates (e.g. month 13, day 31 in February) via `chrono`.
fn datetime_to_unix(dt: &exif::DateTime) -> Option<i64> {
    let naive = NaiveDate::from_ymd_opt(dt.year as i32, dt.month as u32, dt.day as u32)?
        .and_hms_opt(dt.hour as u32, dt.minute as u32, dt.second as u32)?;

    match dt.offset {
        Some(minutes) => {
            let tz = FixedOffset::east_opt(minutes as i32 * 60)?;
            tz.from_local_datetime(&naive)
                .single()
                .map(|t| t.timestamp())
        }
        None => Some(naive.and_utc().timestamp()),
    }
}

fn extract_gps_coord(
    exif_data: &exif::Exif,
    coord_tag: exif::Tag,
    ref_tag: exif::Tag,
) -> Option<f64> {
    let coord_field = exif_data.get_field(coord_tag, exif::In::PRIMARY)?;
    // The N/S/E/W reference is read from the raw ASCII bytes. The Display
    // formatting both pre-consolidation implementations used is
    // quote-wrapped (`"N\x00"`), which never compares equal to "S"/"W" and
    // silently dropped the sign.
    let reference = get_ascii_str(exif_data, ref_tag)?;

    if let exif::Value::Rational(ref dms) = coord_field.value {
        dms_to_decimal(dms, &reference)
    } else {
        None
    }
}

/// Sole caller: `extract_gps_coord` (GPS degrees/minutes/seconds -> decimal).
fn dms_to_decimal(dms: &[exif::Rational], reference: &str) -> Option<f64> {
    if dms.len() < 3 {
        return None;
    }
    let deg = rational_to_f64(&dms[0])?;
    let min = rational_to_f64(&dms[1])?;
    let sec = rational_to_f64(&dms[2])?;
    let decimal = deg + min / 60.0 + sec / 3600.0;
    Some(if reference == "S" || reference == "W" {
        -decimal
    } else {
        decimal
    })
}

/// Sole caller: `dms_to_decimal`.
///
/// Returns `None` when the denominator is zero instead of panicking on the
/// division — a malformed EXIF tag must not abort metadata extraction.
fn rational_to_f64(r: &exif::Rational) -> Option<f64> {
    if r.denom == 0 {
        None
    } else {
        Some(r.num as f64 / r.denom as f64)
    }
}

/// First ASCII value of a tag as a UTF-8 string.
///
/// EXIF ASCII values are NUL-terminated; the terminator (and anything after
/// it) is stripped so `"Nikon\0"` comes back as `"Nikon"`.
fn get_ascii_str(exif_data: &exif::Exif, tag: exif::Tag) -> Option<String> {
    let bytes = get_ascii_bytes(exif_data, tag)?;
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).ok().map(str::to_string)
}

/// `s` cut to at most [`MAX_ASCII_BYTES`] on a character boundary.
fn truncated(mut s: String) -> String {
    if s.len() > MAX_ASCII_BYTES {
        let end = (0..=MAX_ASCII_BYTES)
            .rev()
            .find(|&i| s.is_char_boundary(i))
            .unwrap_or(0);
        s.truncate(end);
    }
    s
}

fn get_rational_field(exif_data: &exif::Exif, tag: exif::Tag) -> Option<f64> {
    let field = exif_data.get_field(tag, exif::In::PRIMARY)?;
    if let exif::Value::Rational(ref vals) = field.value {
        vals.first().and_then(rational_to_f64)
    } else {
        None
    }
}

fn get_uint_field(exif_data: &exif::Exif, tag: exif::Tag) -> Option<u64> {
    let field = exif_data.get_field(tag, exif::In::PRIMARY)?;
    match &field.value {
        exif::Value::Short(vals) => vals.first().map(|v| *v as u64),
        exif::Value::Long(vals) => vals.first().map(|v| *v as u64),
        _ => None,
    }
}

/// Raw ASCII bytes of a tag (no NUL stripping), needed by
/// `DateTime::from_ascii` / `DateTime::parse_offset`.
fn get_ascii_bytes(exif_data: &exif::Exif, tag: exif::Tag) -> Option<&[u8]> {
    let field = exif_data.get_field(tag, exif::In::PRIMARY)?;
    match field.value {
        exif::Value::Ascii(ref vec) => vec.first().map(|v| v.as_slice()),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
