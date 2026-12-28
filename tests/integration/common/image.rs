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

/// A real, decodable 24-bit BMP of `w`×`h` whose pixels start with `salt`
/// (so every call can make unique content); the format needs no encoder.
pub fn bmp(w: u32, h: u32, salt: &[u8]) -> Vec<u8> {
    let row = (w * 3).div_ceil(4) * 4;
    let data_len = row * h;
    let mut b = Vec::with_capacity(54 + data_len as usize);
    b.extend_from_slice(b"BM");
    b.extend_from_slice(&(54 + data_len).to_le_bytes());
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&54u32.to_le_bytes());
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&(w as i32).to_le_bytes());
    b.extend_from_slice(&(h as i32).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(&data_len.to_le_bytes());
    b.extend_from_slice(&2835i32.to_le_bytes());
    b.extend_from_slice(&2835i32.to_le_bytes());
    b.extend_from_slice(&[0; 8]);
    let mut salt = salt.iter().copied();
    for y in 0..h {
        for x in 0..w {
            let blue = salt.next().unwrap_or((x * 7) as u8);
            b.extend_from_slice(&[blue, (y * 5) as u8, 128]);
        }
        b.resize(b.len() + (row - w * 3) as usize, 0);
    }
    b
}

/// A real, decodable uncompressed 8-bit grayscale TIFF of `w`×`h` whose
/// pixels start with `salt` — the container camera RAW files share.
pub fn tiff(w: u32, h: u32, salt: &[u8]) -> Vec<u8> {
    const ENTRIES: u16 = 9;
    let data_at = 8 + 2 + 12 * u32::from(ENTRIES) + 4;
    let mut b = b"II*\0".to_vec();
    b.extend_from_slice(&8u32.to_le_bytes());
    b.extend_from_slice(&ENTRIES.to_le_bytes());
    // (tag, type: 3 SHORT / 4 LONG, value), ascending by tag.
    for (tag, kind, value) in [
        (256u16, 4u16, w),
        (257, 4, h),
        (258, 3, 8),
        (259, 3, 1),
        (262, 3, 1),
        (273, 4, data_at),
        (277, 3, 1),
        (278, 4, h),
        (279, 4, w * h),
    ] {
        b.extend_from_slice(&tag.to_le_bytes());
        b.extend_from_slice(&kind.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&value.to_le_bytes());
    }
    b.extend_from_slice(&0u32.to_le_bytes());
    let mut salt = salt.iter().copied();
    for i in 0..w * h {
        b.push(salt.next().unwrap_or((i * 3) as u8));
    }
    b
}
