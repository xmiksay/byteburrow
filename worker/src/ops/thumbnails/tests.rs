use std::io::Cursor;

use image::{ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};

use super::*;

fn encoded(image: DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, format).expect("encode test image");
    out.into_inner()
}

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let image = RgbImage::from_fn(w, h, |x, _| Rgb([(x % 256) as u8, 40, 200]));
    encoded(DynamicImage::ImageRgb8(image), ImageFormat::Jpeg)
}

/// `jpeg` with an EXIF APP1 segment carrying `Orientation = value`.
fn jpeg_oriented(w: u32, h: u32, value: u16) -> Vec<u8> {
    let field = ::exif::Field {
        tag: ::exif::Tag::Orientation,
        ifd_num: ::exif::In::PRIMARY,
        value: ::exif::Value::Short(vec![value]),
    };
    let mut writer = ::exif::experimental::Writer::new();
    writer.push_field(&field);
    let mut tiff = Cursor::new(Vec::new());
    writer.write(&mut tiff, false).expect("write exif");
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff.into_inner());
    let len = u16::try_from(payload.len() + 2).expect("small segment");
    let plain = jpeg(w, h);
    let mut out = plain[..2].to_vec(); // SOI
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&plain[2..]);
    out
}

fn dims(webp: &[u8]) -> (u32, u32) {
    let image = image::load_from_memory_with_format(webp, ImageFormat::WebP).expect("decode webp");
    (image.width(), image.height())
}

fn sizes(out: &[(&'static str, Vec<u8>)]) -> Vec<(&'static str, (u32, u32))> {
    out.iter().map(|(name, data)| (*name, dims(data))).collect()
}

#[test]
fn fit_keeps_the_aspect_and_never_upscales() {
    assert_eq!(fit((4000, 3000), 1280), (1280, 960));
    assert_eq!(fit((3000, 4000), 384), (288, 384));
    assert_eq!(fit((100, 50), 1280), (100, 50));
    assert_eq!(fit((1280, 1280), 1280), (1280, 1280));
    // A long strip keeps at least one pixel across.
    assert_eq!(fit((100_000, 10), 128), (128, 1));
    assert_eq!(fit((10, 100_000), 128), (1, 128));
}

#[test]
fn every_size_is_webp_with_its_long_edge() {
    let out = render(&jpeg(2000, 1000), &ThumbnailSettings::default())
        .expect("render")
        .expect("an image");
    assert_eq!(
        sizes(&out),
        [
            ("large", (1280, 640)),
            ("small", (384, 192)),
            ("mini", (128, 64))
        ]
    );
    assert!(out.iter().all(|(_, data)| is_webp(data)));
}

#[test]
fn a_small_image_keeps_its_size_in_every_rendition() {
    let out = render(&jpeg(100, 60), &ThumbnailSettings::default())
        .expect("render")
        .expect("an image");
    assert_eq!(
        sizes(&out),
        [
            ("large", (100, 60)),
            ("small", (100, 60)),
            ("mini", (100, 60))
        ]
    );
}

#[test]
fn exif_orientation_is_applied() {
    // 6 = rotate 90° clockwise: a landscape original shows as portrait.
    let out = render(&jpeg_oriented(400, 200, 6), &ThumbnailSettings::default())
        .expect("render")
        .expect("an image");
    assert_eq!(sizes(&out)[0], ("large", (200, 400)));
    assert_eq!(sizes(&out)[2], ("mini", (64, 128)));
}

#[test]
fn every_supported_format_decodes_and_alpha_survives() {
    let rgba = RgbaImage::from_pixel(30, 20, Rgba([10, 20, 30, 128]));
    for format in [
        ImageFormat::Png,
        ImageFormat::Gif,
        ImageFormat::Tiff,
        ImageFormat::Bmp,
        ImageFormat::WebP,
    ] {
        let data = encoded(DynamicImage::ImageRgba8(rgba.clone()), format);
        let out = render(&data, &ThumbnailSettings::default())
            .unwrap_or_else(|e| panic!("{format:?}: {e}"))
            .expect("an image");
        assert_eq!(sizes(&out)[2], ("mini", (30, 20)), "{format:?}");
    }
    let png = encoded(DynamicImage::ImageRgba8(rgba), ImageFormat::Png);
    let out = render(&png, &ThumbnailSettings::default())
        .expect("png")
        .expect("an image");
    let back = image::load_from_memory_with_format(&out[0].1, ImageFormat::WebP).expect("webp");
    assert!(back.color().has_alpha(), "alpha kept");
}

#[test]
fn oversized_images_fail_permanently_and_garbage_has_no_thumbnails() {
    let tight = ThumbnailSettings {
        max_pixels: 100 * 100,
        ..Default::default()
    };
    let err = render(&jpeg(101, 100), &tight).expect_err("over the pixel limit");
    assert!(
        !err.retryable && err.message.contains("pixel limit"),
        "{err:?}"
    );
    assert!(render(&jpeg(100, 100), &tight).is_ok());

    for garbage in [
        &b"definitely not an image"[..],
        b"",
        // A truncated JPEG: the right signature, nothing behind it.
        &jpeg(40, 30)[..20],
    ] {
        let out = render(garbage, &ThumbnailSettings::default()).expect("not a failure");
        assert!(out.is_none(), "{garbage:02x?}");
    }
}

/// Serves one image whole.
struct Whole(Vec<u8>);

impl CoreData for Whole {
    fn content(
        &self,
        _task_id: uuid::Uuid,
        range: Option<std::ops::Range<u64>>,
        _limit: u64,
    ) -> Result<Vec<u8>, OpError> {
        assert!(range.is_none(), "thumbnails read the whole image");
        Ok(self.0.clone())
    }
}

fn assignment(size: u64) -> Assignment {
    Assignment {
        task_id: uuid::Uuid::from_u128(9),
        kind: KIND_THUMBNAILS.into(),
        params: serde_json::json!({}),
        content_type: "image/jpeg".into(),
        size,
        name: None,
    }
}

#[test]
fn the_op_fetches_the_content_and_returns_every_size() {
    let data = jpeg(50, 40);
    let op = Thumbnails(ThumbnailSettings::default());
    let Output::Thumbnails(out) = op
        .run(&assignment(data.len() as u64), &Whole(data))
        .expect("run")
    else {
        panic!("not thumbnails");
    };
    let names: Vec<_> = out.iter().map(|(n, _)| *n).collect();
    assert_eq!(names, ["large", "small", "mini"]);

    let err = op
        .run(&assignment(MAX_FULL_BYTES + 1), &Whole(Vec::new()))
        .expect_err("too big to fetch");
    assert!(!err.retryable);

    // Content whose image signature does not decode (corrupt or
    // truncated): done, with no thumbnails.
    let text = b"just text named photo.jpg".to_vec();
    let out = op
        .run(&assignment(text.len() as u64), &Whole(text))
        .expect("no failure");
    assert_eq!(out, Output::Json(TaskResult::Thumbnails { none: true }));
}

/// Serves byte ranges of `data` (an audio file's cover is read by ranges).
struct Ranged(Vec<u8>);

impl CoreData for Ranged {
    fn content(
        &self,
        _task_id: uuid::Uuid,
        range: Option<std::ops::Range<u64>>,
        _limit: u64,
    ) -> Result<Vec<u8>, OpError> {
        let r = range.expect("audio is read by ranges");
        Ok(self.0[r.start as usize..r.end as usize].to_vec())
    }
}

#[test]
fn an_audio_files_cover_art_becomes_its_thumbnails() {
    use crate::media::fixtures::mp3;
    let cover = encoded(
        DynamicImage::ImageRgb8(RgbImage::from_pixel(600, 300, Rgb([10, 20, 30]))),
        ImageFormat::Png,
    );
    let song = mp3(&[("TIT2", "x")], Some(&cover), 5);
    let task = Assignment {
        content_type: "audio/mpeg".into(),
        size: song.len() as u64,
        ..assignment(0)
    };
    let Output::Thumbnails(parts) = Thumbnails(ThumbnailSettings::default())
        .run(&task, &Ranged(song))
        .unwrap()
    else {
        panic!("renditions expected");
    };
    assert_eq!(
        sizes(&parts),
        [
            ("large", (600, 300)),
            ("small", (384, 192)),
            ("mini", (128, 64))
        ]
    );
    let bare = mp3(&[("TIT2", "x")], None, 5);
    let task = Assignment {
        size: bare.len() as u64,
        ..task
    };
    assert_eq!(
        Thumbnails(ThumbnailSettings::default())
            .run(&task, &Ranged(bare))
            .unwrap(),
        Output::Json(TaskResult::Thumbnails { none: true })
    );
}

#[test]
fn an_svg_is_rasterised_into_every_size() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
                   <rect width="20" height="10" fill="#0a0"/></svg>"##
        .to_vec();
    let task = Assignment {
        content_type: svg::SVG_TYPE.into(),
        ..assignment(svg.len() as u64)
    };
    let op = Thumbnails(ThumbnailSettings::default());
    let Output::Thumbnails(out) = op.run(&task, &Whole(svg)).expect("run") else {
        panic!("not thumbnails");
    };
    assert_eq!(
        sizes(&out),
        [
            ("large", (1280, 640)),
            ("small", (384, 192)),
            ("mini", (128, 64))
        ]
    );

    let big = Assignment {
        size: svg::MAX_SVG_BYTES + 1,
        ..task.clone()
    };
    let err = op.run(&big, &Whole(Vec::new())).expect_err("too big");
    assert!(!err.retryable, "{err}");

    let broken = b"<svg xmlns=\"http://www.w3.org/2000/svg\"".to_vec();
    let out = op.run(&task, &Whole(broken)).expect("no failure");
    assert_eq!(out, Output::Json(TaskResult::Thumbnails { none: true }));
}

#[test]
fn the_op_announces_what_it_renders() {
    let op = Thumbnails(ThumbnailSettings::default());
    let types = op.content_types();
    for t in ["image/jpeg", "image/bmp", "image/svg+xml", "audio/*"] {
        assert!(types.contains(&t), "{t}");
    }
    assert!(types.iter().all(|t| crate::api::is_type_pattern(t)));
}
