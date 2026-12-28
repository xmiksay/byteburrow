use super::*;
use std::io::Cursor;

// ── datetime_to_unix (ported from the removed exif-classifier plugin) ──

fn dt(bytes: &[u8], offset: Option<&[u8]>) -> exif::DateTime {
    let mut dt = exif::DateTime::from_ascii(bytes).unwrap();
    if let Some(o) = offset {
        dt.parse_offset(o).unwrap();
    }
    dt
}

#[test]
fn naive_datetime_is_interpreted_as_utc() {
    // 2021-01-01 00:00:00 UTC == 1609459200.
    let dt = dt(b"2021:01:01 00:00:00", None);
    assert_eq!(datetime_to_unix(&dt), Some(1_609_459_200));
}

#[test]
fn known_epoch_reference() {
    // The Unix epoch itself.
    let dt = dt(b"1970:01:01 00:00:00", None);
    assert_eq!(datetime_to_unix(&dt), Some(0));
}

#[test]
fn positive_offset_shifts_earlier_in_utc() {
    // 12:00:00 at +02:00 is 10:00:00 UTC.
    let with_off = dt(b"2021:06:15 12:00:00", Some(b"+02:00"));
    let as_utc = dt(b"2021:06:15 10:00:00", None);
    assert_eq!(datetime_to_unix(&with_off), datetime_to_unix(&as_utc));
}

#[test]
fn negative_offset_shifts_later_in_utc() {
    // 12:00:00 at -05:00 is 17:00:00 UTC.
    let with_off = dt(b"2021:06:15 12:00:00", Some(b"-05:00"));
    let as_utc = dt(b"2021:06:15 17:00:00", None);
    assert_eq!(datetime_to_unix(&with_off), datetime_to_unix(&as_utc));
}

#[test]
fn pre_epoch_date_is_negative() {
    // 1969-12-31 23:59:59 UTC is one second before the epoch.
    let dt = dt(b"1969:12:31 23:59:59", None);
    assert_eq!(datetime_to_unix(&dt), Some(-1));
}

#[test]
fn leap_day_is_valid() {
    // 2020-02-29 is a real date (2020 is a leap year).
    let dt = dt(b"2020:02:29 00:00:00", None);
    assert_eq!(datetime_to_unix(&dt), Some(1_582_934_400));
}

#[test]
fn invalid_date_is_rejected() {
    // from_ascii is lenient about field ranges; ensure chrono rejects
    // an impossible calendar date instead of producing a bogus epoch.
    let mut dt = exif::DateTime::from_ascii(b"2021:02:30 00:00:00").unwrap();
    dt.offset = None;
    assert_eq!(datetime_to_unix(&dt), None);
}

// ── rational_to_f64 / dms_to_decimal ───────────────────────────

fn rat(num: u32, denom: u32) -> exif::Rational {
    exif::Rational { num, denom }
}

#[test]
fn rational_to_f64_basic() {
    let r = rat(1, 2);
    assert_eq!(rational_to_f64(&r), Some(0.5));
}

#[test]
fn rational_to_f64_zero_denom_is_none_not_panic() {
    // Regression: dividing by a zero EXIF denominator used to panic and
    // abort the whole metadata-extraction job.
    let r = rat(48, 0);
    assert_eq!(rational_to_f64(&r), None);
}

#[test]
fn dms_to_decimal_north_positive() {
    // 48°51'24" N → 48.8567°
    let dms = [rat(48, 1), rat(51, 1), rat(24, 1)];
    let val = dms_to_decimal(&dms, "N").unwrap();
    assert!((val - (48.0 + 51.0 / 60.0 + 24.0 / 3600.0)).abs() < 1e-9);
    assert!(val > 0.0);
}

#[test]
fn dms_to_decimal_west_negative() {
    // 2°21'07" W → -2.3519°
    let dms = [rat(2, 1), rat(21, 1), rat(7, 1)];
    let val = dms_to_decimal(&dms, "W").unwrap();
    assert!((val + (2.0 + 21.0 / 60.0 + 7.0 / 3600.0)).abs() < 1e-9);
    assert!(val < 0.0);
}

#[test]
fn dms_to_decimal_too_few_components_is_none() {
    let dms = [rat(1, 1), rat(2, 1)];
    assert_eq!(dms_to_decimal(&dms, "N"), None);
}

#[test]
fn dms_to_decimal_zero_denom_component_is_none() {
    // Any of the three rationals having a zero denominator must propagate
    // None rather than panic.
    let dms = [rat(1, 1), rat(2, 0), rat(3, 1)];
    assert_eq!(dms_to_decimal(&dms, "N"), None);
}

// ── parse_exif over embedded EXIF bytes ────────────────────────
//
// Fixtures are built with the exif crate's own writer and parsed back,
// so the tests stay pure (no files on disk, no database).

fn ascii(val: &[u8]) -> exif::Value {
    exif::Value::Ascii(vec![val.to_vec()])
}

fn short(v: u16) -> exif::Value {
    exif::Value::Short(vec![v])
}

fn rational(num: u32, denom: u32) -> exif::Value {
    exif::Value::Rational(vec![exif::Rational { num, denom }])
}

fn dms(deg: u32, min: u32, sec: u32) -> exif::Value {
    exif::Value::Rational(vec![
        exif::Rational { num: deg, denom: 1 },
        exif::Rational { num: min, denom: 1 },
        exif::Rational { num: sec, denom: 1 },
    ])
}

fn field(tag: exif::Tag, value: exif::Value) -> exif::Field {
    exif::Field {
        tag,
        ifd_num: exif::In::PRIMARY,
        value,
    }
}

/// Serialize `fields` into a raw EXIF blob and parse it back the same way
/// `extract_exif` does after reading a container.
fn parse_fields(fields: &[exif::Field]) -> exif::Exif {
    let mut writer = exif::experimental::Writer::new();
    for f in fields {
        writer.push_field(f);
    }
    let mut buf = Cursor::new(Vec::new());
    writer.write(&mut buf, /* little_endian = */ true).unwrap();
    exif::Reader::new()
        .read_raw(buf.into_inner())
        .expect("fixture must round-trip through the exif reader")
}

#[test]
fn camera_metadata_lands_in_custom_exif_map() {
    let exif_data = parse_fields(&[
        field(exif::Tag::Make, ascii(b"Nikon\0")),
        field(exif::Tag::Model, ascii(b"Z 6\0")),
        field(exif::Tag::Software, ascii(b"1.00\0")),
        field(exif::Tag::FocalLength, rational(240, 10)),
        field(exif::Tag::FNumber, rational(28, 10)),
        field(exif::Tag::ISOSpeed, short(200)),
        field(exif::Tag::PixelXDimension, short(4000)),
        field(exif::Tag::PixelYDimension, short(6000)),
        field(exif::Tag::Orientation, short(6)),
    ]);

    let merged = parse_exif(&exif_data);
    let exif_map = merged
        .custom
        .get(EXIF_CUSTOM_KEY)
        .and_then(|v| v.as_object())
        .expect("custom[\"exif\"] must exist");

    // ASCII values are NUL-trimmed (the plugin's display-based version
    // left the terminator escaped inside the string).
    assert_eq!(exif_map["make"], serde_json::json!("Nikon"));
    assert_eq!(exif_map["model"], serde_json::json!("Z 6"));
    assert_eq!(exif_map["software"], serde_json::json!("1.00"));
    assert_eq!(exif_map["focal_length"], serde_json::json!(24.0));
    assert_eq!(exif_map["f_number"], serde_json::json!(2.8));
    assert_eq!(exif_map["iso"], serde_json::json!(200));
    assert_eq!(exif_map["width"], serde_json::json!(4000));
    assert_eq!(exif_map["height"], serde_json::json!(6000));
    assert_eq!(exif_map["orientation"], serde_json::json!(6));

    // No GPS/date tags in the fixture → no structured fields, no mirrors.
    assert!(merged.latitude.is_none());
    assert!(merged.longitude.is_none());
    assert!(merged.date_unix.is_none());
    assert!(exif_map.get("latitude").is_none());
    assert!(exif_map.get("date_unix").is_none());
}

#[test]
fn gps_and_date_with_offset_are_extracted() {
    let exif_data = parse_fields(&[
        field(exif::Tag::GPSLatitude, dms(48, 51, 24)),
        field(exif::Tag::GPSLatitudeRef, ascii(b"N\0")),
        field(exif::Tag::GPSLongitude, dms(2, 21, 7)),
        field(exif::Tag::GPSLongitudeRef, ascii(b"W\0")),
        field(exif::Tag::DateTimeOriginal, ascii(b"2021:06:15 12:00:00")),
        field(exif::Tag::OffsetTimeOriginal, ascii(b"+02:00")),
    ]);

    let merged = parse_exif(&exif_data);

    let expected_lat = 48.0 + 51.0 / 60.0 + 24.0 / 3600.0;
    let expected_lon = 2.0 + 21.0 / 60.0 + 7.0 / 3600.0;
    assert!((merged.latitude.unwrap() - expected_lat).abs() < 1e-9);
    assert!((merged.longitude.unwrap() + expected_lon).abs() < 1e-9);

    // 12:00:00 at +02:00 is 10:00:00 UTC.
    let expected_ts = chrono::NaiveDate::from_ymd_opt(2021, 6, 15)
        .unwrap()
        .and_hms_opt(10, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp();
    assert_eq!(merged.date_unix, Some(expected_ts));

    // The structured fields are mirrored into custom["exif"].
    let exif_map = merged
        .custom
        .get(EXIF_CUSTOM_KEY)
        .and_then(|v| v.as_object())
        .expect("custom[\"exif\"] must exist");
    assert_eq!(exif_map["date_unix"], serde_json::json!(expected_ts));
    assert!(exif_map["longitude"].as_f64().unwrap() < 0.0);
}

#[test]
fn southern_and_western_references_flip_the_sign() {
    // The reference is read from raw ASCII bytes; the Display-based
    // comparison both pre-consolidation implementations used was
    // quote-wrapped, so these used to come back positive.
    let exif_data = parse_fields(&[
        field(exif::Tag::GPSLatitude, dms(33, 52, 0)),
        field(exif::Tag::GPSLatitudeRef, ascii(b"S\0")),
        field(exif::Tag::GPSLongitude, dms(151, 12, 0)),
        field(exif::Tag::GPSLongitudeRef, ascii(b"E\0")),
    ]);

    let merged = parse_exif(&exif_data);
    assert!(merged.latitude.unwrap() < 0.0, "S reference must negate");
    assert!(
        merged.longitude.unwrap() > 0.0,
        "E reference stays positive"
    );
}

#[test]
fn naive_datetime_without_offset_reads_as_utc() {
    let exif_data = parse_fields(&[field(
        exif::Tag::DateTimeOriginal,
        ascii(b"2021:01:01 00:00:00"),
    )]);

    let merged = parse_exif(&exif_data);
    assert_eq!(merged.date_unix, Some(1_609_459_200));
}

#[test]
fn unrelated_tags_produce_an_empty_result() {
    let exif_data = parse_fields(&[field(exif::Tag::ImageDescription, ascii(b"a caption\0"))]);

    let merged = parse_exif(&exif_data);
    assert!(merged.custom.is_empty());
    assert!(merged.latitude.is_none());
    assert!(merged.longitude.is_none());
    assert!(merged.date_unix.is_none());
}

/// A minimal JPEG whose APP1 segment carries `fields`.
fn jpeg(fields: &[exif::Field]) -> Vec<u8> {
    let mut writer = exif::experimental::Writer::new();
    for f in fields {
        writer.push_field(f);
    }
    let mut tiff = Cursor::new(Vec::new());
    writer.write(&mut tiff, false).unwrap();
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff.into_inner());
    let len = u16::try_from(payload.len() + 2).unwrap();
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    jpeg.extend_from_slice(&len.to_be_bytes());
    jpeg.extend_from_slice(&payload);
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    jpeg
}

#[test]
fn a_jpeg_container_is_read_from_memory() {
    let jpeg = jpeg(&[field(exif::Tag::Make, ascii(b"Nikon\0"))]);

    let found = try_extract(&mut Cursor::new(&jpeg)).expect("EXIF found");
    assert_eq!(
        found.custom[EXIF_CUSTOM_KEY]["make"],
        serde_json::json!("Nikon")
    );
    // A head cut inside the APP1 segment is an error, not an empty result.
    assert!(try_extract(&mut Cursor::new(&jpeg[..10])).is_err());
}

#[test]
fn validate_accepts_parsed_results_and_rejects_foreign_or_bogus_data() {
    let ok = ExifMetadata {
        custom: serde_json::json!({ "exif": { "make": "Nikon" } })
            .as_object()
            .unwrap()
            .clone(),
        latitude: Some(50.0),
        longitude: Some(-14.0),
        date_unix: Some(0),
    };
    assert!(ok.validate().is_ok());
    assert!(ExifMetadata::default().validate().is_ok());

    let mut foreign = ok.clone();
    foreign
        .custom
        .insert("face_embeddings".into(), serde_json::json!([]));
    assert!(foreign.validate().is_err());

    let mut not_object = ExifMetadata::default();
    not_object
        .custom
        .insert("exif".into(), serde_json::json!("x"));
    assert!(not_object.validate().is_err());

    let mut huge = ExifMetadata::default();
    huge.custom.insert(
        "exif".into(),
        serde_json::json!({ "software": "x".repeat(MAX_CUSTOM_BYTES) }),
    );
    assert!(huge.validate().is_err());

    for (lat, lon) in [(91.0, 0.0), (0.0, -181.0), (f64::NAN, 0.0)] {
        let bad = ExifMetadata {
            latitude: Some(lat),
            longitude: Some(lon),
            ..Default::default()
        };
        assert!(bad.validate().is_err(), "{lat} {lon}");
    }

    // A date Postgres cannot store would fail the insert with a 500.
    for date in [-6_400_000_000_000, 9_000_000_000_000] {
        let bad = ExifMetadata {
            date_unix: Some(date),
            ..Default::default()
        };
        assert!(bad.validate().is_err(), "{date}");
    }
    for date in [*DATE_UNIX_RANGE.start(), *DATE_UNIX_RANGE.end()] {
        let edge = ExifMetadata {
            date_unix: Some(date),
            ..Default::default()
        };
        assert!(edge.validate().is_ok(), "{date}");
        assert!(chrono::DateTime::from_timestamp(date, 0).is_some());
    }
}

#[test]
fn unreadable_file_yields_an_empty_result() {
    let merged = extract_exif(Path::new("/nonexistent/byteburrow-test.jpg"));
    assert!(merged.custom.is_empty());
    assert!(merged.latitude.is_none());
    assert!(merged.longitude.is_none());
    assert!(merged.date_unix.is_none());
}

#[test]
fn malformed_values_are_dropped_so_core_and_worker_store_the_same() {
    let long = "é".repeat(5_000);
    let jpeg = jpeg(&[
        // 200° north: no such latitude.
        field(exif::Tag::GPSLatitude, dms(200, 0, 0)),
        field(exif::Tag::GPSLatitudeRef, ascii(b"N\0")),
        field(exif::Tag::GPSLongitude, dms(14, 25, 0)),
        field(exif::Tag::GPSLongitudeRef, ascii(b"E\0")),
        // Past year 9999 in UTC.
        field(exif::Tag::DateTimeOriginal, ascii(b"9999:12:31 23:00:00")),
        field(exif::Tag::OffsetTimeOriginal, ascii(b"-05:00")),
        field(exif::Tag::Make, ascii(long.as_bytes())),
        field(exif::Tag::Model, ascii(long.as_bytes())),
        field(exif::Tag::Software, ascii(long.as_bytes())),
    ]);

    // The worker's path: the bytes fetched from core.
    let worker = try_extract(&mut Cursor::new(&jpeg)).expect("EXIF found");
    // Core's fallback: the file on disk (next to the test binary, not /tmp).
    let path = std::env::current_exe()
        .unwrap()
        .with_file_name(format!("exif-fixture-{}.jpg", std::process::id()));
    std::fs::write(&path, &jpeg).unwrap();
    let core = extract_exif(&path);
    std::fs::remove_file(&path).unwrap();

    assert_eq!(core, worker);
    assert_eq!(worker.latitude, None);
    assert!((worker.longitude.unwrap() - (14.0 + 25.0 / 60.0)).abs() < 1e-9);
    assert_eq!(worker.date_unix, None);
    let make = worker.custom[EXIF_CUSTOM_KEY]["make"].as_str().unwrap();
    assert!(make.len() <= MAX_ASCII_BYTES && make.starts_with("é"));
    // Core accepts what the worker sends.
    assert_eq!(worker.validate(), Ok(()));
}
