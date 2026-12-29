use std::io::Cursor;
use std::time::Duration;

use base64::Engine;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use uuid::Uuid;

use super::colors::{dominant, nearest};
use super::*;
use crate::api::{ColorShare, PALETTE};
use crate::llm::tests::{answer, llm, serve};

struct Bytes(Vec<u8>);

impl CoreData for Bytes {
    fn content(
        &self,
        _: Uuid,
        _: Option<std::ops::Range<u64>>,
        _: u64,
    ) -> Result<Vec<u8>, OpError> {
        Ok(self.0.clone())
    }
}

/// A `w`×`h` PNG: the left `blue_cols` columns blue, the rest white.
fn png(w: u32, h: u32, blue_cols: u32) -> Vec<u8> {
    let image = RgbaImage::from_fn(w, h, |x, _| {
        if x < blue_cols {
            Rgba([0, 0, 255, 255])
        } else {
            Rgba([255, 255, 255, 255])
        }
    });
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(image)
        .write_to(&mut out, ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn task(size: usize) -> Assignment {
    Assignment {
        task_id: Uuid::from_u128(9),
        kind: KIND_ANALYZE.into(),
        params: serde_json::json!({}),
        content_type: "image/png".into(),
        size: size as u64,
        name: None,
    }
}

fn analyzed(out: Output) -> AnalyzeResult {
    match out {
        Output::Json(TaskResult::Analyze(r)) => r,
        other => panic!("not an analyze result: {other:?}"),
    }
}

fn share(name: &str, share: f64) -> ColorShare {
    ColorShare {
        name: name.into(),
        share,
    }
}

#[test]
fn every_palette_anchor_names_itself() {
    for (i, (name, rgb)) in PALETTE.iter().enumerate() {
        assert_eq!(nearest(*rgb), i, "{name}");
    }
    assert_eq!(PALETTE[nearest([10, 10, 240])].0, "blue");
    assert_eq!(PALETTE[nearest([250, 250, 250])].0, "white");
}

#[test]
fn dominant_colours_are_ranked_shares_of_opaque_pixels() {
    let image = image::load_from_memory(&png(50, 10, 30)).unwrap();
    assert_eq!(dominant(&image), [share("blue", 0.6), share("white", 0.4)]);
    let clear = DynamicImage::ImageRgba8(RgbaImage::from_pixel(8, 8, Rgba([255, 0, 0, 0])));
    assert!(dominant(&clear).is_empty());
    // Four colours: only the three largest are kept, shares never sum over 1.
    let quad = RgbaImage::from_fn(64, 64, |x, _| match x {
        0..30 => Rgba([255, 0, 0, 255]),
        30..50 => Rgba([0, 128, 0, 255]),
        50..60 => Rgba([0, 0, 255, 255]),
        _ => Rgba([0, 0, 0, 255]),
    });
    let top = dominant(&DynamicImage::ImageRgba8(quad));
    let names: Vec<_> = top.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["red", "green", "blue"]);
    assert!(top.iter().map(|c| c.share).sum::<f64>() <= 1.0);
}

#[test]
fn reduced_fits_the_long_edge_and_never_enlarges() {
    let wide = DynamicImage::ImageRgba8(RgbaImage::new(1600, 800));
    let r = reduced(wide, LLM_EDGE);
    assert_eq!((r.width(), r.height()), (512, 256));
    let small = DynamicImage::ImageRgba8(RgbaImage::new(20, 10));
    let r = reduced(small, LLM_EDGE);
    assert_eq!((r.width(), r.height()), (20, 10));
}

#[test]
fn without_an_llm_only_colours_are_returned() {
    let data = png(20, 10, 10);
    let op = Analyze {
        max_pixels: 1_000_000,
        llm: None,
    };
    let staged = op
        .run_staged(&task(data.len()), &Bytes(data.clone()))
        .unwrap();
    let Staged::Done(out) = staged else {
        panic!("no wait without an LLM");
    };
    let result = analyzed(out);
    assert_eq!(result.keywords, None);
    assert_eq!(result.colors, [share("blue", 0.5), share("white", 0.5)]);
    assert_eq!(result.validate(), Ok(()));
}

#[test]
fn the_llm_sees_a_small_jpeg_and_its_keywords_join_the_colours() {
    let data = png(1600, 800, 800);
    let (url, rx) = serve(200, answer(r#"["Sky", "sea"]"#), Duration::ZERO);
    let op = Analyze {
        max_pixels: 10_000_000,
        llm: Some(Arc::new(llm(url, Duration::from_secs(5)))),
    };
    let Staged::Wait(wait) = op.run_staged(&task(data.len()), &Bytes(data)).unwrap() else {
        panic!("the LLM call is a wait");
    };
    let result = analyzed(wait());
    assert_eq!(result.keywords, Some(vec!["sky".into(), "sea".into()]));
    // The colours come from the same 512 px image the LLM sees.
    assert_eq!(result.colors, [share("blue", 0.5), share("white", 0.5)]);
    let (_, body) = rx.recv().unwrap();
    let url = body["messages"][0]["content"][1]["image_url"]["url"]
        .as_str()
        .unwrap()
        .to_string();
    let b64 = url
        .strip_prefix("data:image/jpeg;base64,")
        .expect("a JPEG data URL");
    let jpeg = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .unwrap();
    let seen = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg).unwrap();
    assert_eq!((seen.width(), seen.height()), (512, 256));
}

#[test]
fn a_failing_llm_keeps_the_colours_and_drops_the_keywords() {
    let data = png(20, 10, 10);
    let (url, _rx) = serve(503, "{}".into(), Duration::ZERO);
    let op = Analyze {
        max_pixels: 1_000_000,
        llm: Some(Arc::new(llm(url, Duration::from_secs(5)))),
    };
    let result = analyzed(op.run(&task(data.len()), &Bytes(data)).unwrap());
    assert_eq!(result.keywords, None);
    assert_eq!(result.colors.len(), 2);
}

#[test]
fn an_llm_unsure_of_everything_stores_no_keywords() {
    let data = png(20, 10, 10);
    let (url, _rx) = serve(200, answer("[]"), Duration::ZERO);
    let op = Analyze {
        max_pixels: 1_000_000,
        llm: Some(Arc::new(llm(url, Duration::from_secs(5)))),
    };
    let result = analyzed(op.run(&task(data.len()), &Bytes(data)).unwrap());
    // `Some` of none: stored as no keywords (replacing any), not skipped.
    assert_eq!(result.keywords, Some(vec![]));
    assert_eq!(result.colors.len(), 2);
}

#[test]
fn undecodable_content_is_an_empty_result_and_huge_content_fails() {
    let op = Analyze {
        max_pixels: 1_000_000,
        llm: None,
    };
    let junk = b"\x89PNG\r\n\x1a\ntruncated".to_vec();
    let out = op.run(&task(junk.len()), &Bytes(junk)).unwrap();
    assert_eq!(analyzed(out), AnalyzeResult::default());
    let err = op
        .run(&task(MAX_FULL_BYTES as usize + 1), &Bytes(Vec::new()))
        .unwrap_err();
    assert!(!err.retryable && !err.lease_lost, "{err:?}");
    let big = png(2000, 1000, 10);
    let small = Analyze {
        max_pixels: 1000,
        llm: None,
    };
    assert!(
        small.run(&task(big.len()), &Bytes(big)).is_err(),
        "over the pixel limit"
    );
}
