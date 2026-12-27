//! The job runner still extracts EXIF metadata after the plugin pipeline left
//! core (#88): a `ProcessFile` job for an image with GPS + capture date lands
//! in the `photo` and `meta` rows, with no plugins and no thumbnails involved.

mod common;

use std::io::Cursor;
use std::time::{Duration, Instant};

use byteburrow::entity::{meta, photo};
use byteburrow::job::{Job, JobRunner, ProcessMode};
use common::{make_storage, make_user, runtime, test_db};
use sea_orm::EntityTrait;
use sha2::{Digest, Sha256};

fn rational(num: u32) -> exif::Rational {
    exif::Rational { num, denom: 1 }
}

fn field(tag: exif::Tag, value: exif::Value) -> exif::Field {
    exif::Field {
        tag,
        ifd_num: exif::In::PRIMARY,
        value,
    }
}

/// A minimal JPEG container (SOI, one APP1 "Exif" segment, EOI) carrying
/// GPS 50°5'0"N 14°25'0"E and DateTimeOriginal 2021-06-15 12:00:00 UTC.
fn jpeg_with_exif() -> Vec<u8> {
    let fields = [
        field(
            exif::Tag::GPSLatitude,
            exif::Value::Rational(vec![rational(50), rational(5), rational(0)]),
        ),
        field(
            exif::Tag::GPSLatitudeRef,
            exif::Value::Ascii(vec![b"N".to_vec()]),
        ),
        field(
            exif::Tag::GPSLongitude,
            exif::Value::Rational(vec![rational(14), rational(25), rational(0)]),
        ),
        field(
            exif::Tag::GPSLongitudeRef,
            exif::Value::Ascii(vec![b"E".to_vec()]),
        ),
        field(
            exif::Tag::DateTimeOriginal,
            exif::Value::Ascii(vec![b"2021:06:15 12:00:00".to_vec()]),
        ),
        field(exif::Tag::Make, exif::Value::Ascii(vec![b"Nikon".to_vec()])),
    ];
    let mut writer = exif::experimental::Writer::new();
    for f in &fields {
        writer.push_field(f);
    }
    let mut tiff = Cursor::new(Vec::new());
    writer.write(&mut tiff, false).expect("write EXIF blob");
    let tiff = tiff.into_inner();

    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let segment_len = u16::try_from(payload.len() + 2).expect("APP1 fits in a segment");

    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    jpeg.extend_from_slice(&segment_len.to_be_bytes());
    jpeg.extend_from_slice(&payload);
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    jpeg
}

#[test]
fn process_file_job_extracts_exif_into_photo_and_meta() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "exif", "pw").await;
        let (stor, root) = make_storage(&db, &owner).await;

        let bytes = jpeg_with_exif();
        std::fs::write(root.join("photo.jpg"), &bytes).expect("write fixture");
        let hash = Sha256::digest(&bytes).to_vec();

        let (runner, sender) = JobRunner::new(db.clone());
        let runner_thread = std::thread::spawn(move || runner.run());
        sender
            .send(Job::ProcessFile {
                storage_id: stor.id,
                path: "photo.jpg".into(),
                mode: ProcessMode::Auto,
            })
            .await
            .expect("enqueue job");
        // Closing the channel makes `run` drain the in-flight job and return.
        drop(sender);
        tokio::task::spawn_blocking(move || runner_thread.join().expect("runner thread"))
            .await
            .expect("join runner");

        let deadline = Instant::now() + Duration::from_secs(5);
        let row = loop {
            if let Some(row) = photo::Entity::find_by_id(hash.clone())
                .one(&db)
                .await
                .expect("query photo")
            {
                break row;
            }
            assert!(Instant::now() < deadline, "photo row never appeared");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };

        let lat = row.latitude.expect("latitude extracted");
        let lon = row.longitude.expect("longitude extracted");
        assert!((lat - (50.0 + 5.0 / 60.0)).abs() < 1e-9, "lat {lat}");
        assert!((lon - (14.0 + 25.0 / 60.0)).abs() < 1e-9, "lon {lon}");
        assert_eq!(
            row.date.map(|d| d.and_utc().timestamp()),
            Some(1_623_758_400),
            "2021-06-15 12:00:00 UTC"
        );

        let meta_row = meta::Entity::find_by_id(hash)
            .one(&db)
            .await
            .expect("query meta")
            .expect("meta row");
        assert_eq!(meta_row.custom["exif"]["make"], serde_json::json!("Nikon"));
        assert!(meta_row.keywords.is_empty(), "no keyword producer in core");

        std::fs::remove_dir_all(root).ok();
    });
}
