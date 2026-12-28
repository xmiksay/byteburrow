//! Image fixtures.

use std::io::Cursor;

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
pub fn jpeg_with_exif() -> Vec<u8> {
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
