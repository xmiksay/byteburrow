use super::*;

fn raw(bbox: [f32; 4]) -> RawFace {
    RawFace {
        bbox,
        landmarks: [
            [10.0, 20.0],
            [30.0, 20.0],
            [20.0, 30.0],
            [12.0, 40.0],
            [28.0, 40.0],
        ],
        score: 0.97,
    }
}

#[test]
fn a_broken_optional_model_is_left_out() {
    assert!(optional_embedder(None).is_none(), "unset: not served");
    // Beside the test binary, not in /tmp.
    let exe = std::env::current_exe().expect("exe");
    let missing = exe.with_file_name(format!("missing-{}.onnx", std::process::id()));
    assert!(optional_embedder(Some(&missing)).is_none(), "missing file");
    let junk = exe.with_file_name(format!("junk-{}.onnx", std::process::id()));
    std::fs::write(&junk, b"not an onnx model").expect("write");
    let loaded = optional_embedder(Some(&junk));
    let _ = std::fs::remove_file(&junk);
    assert!(loaded.is_none(), "unloadable file");
}

#[test]
fn detections_are_normalised_into_the_image() {
    let f = normalise(&raw([50.0, 25.0, 100.0, 50.0]), (200, 100));
    assert_eq!(
        f.bbox,
        BBox {
            x: 0.25,
            y: 0.25,
            w: 0.5,
            h: 0.5
        }
    );
    assert_eq!(f.landmarks[0], [0.05, 0.2]);
    assert_eq!(to_pixels(&f.landmarks, (200, 100))[0], [10.0, 20.0]);

    // A box sticking out of the image is clipped to it.
    let edge = normalise(&raw([-20.0, 80.0, 60.0, 40.0]), (200, 100));
    assert_eq!(edge.bbox.x, 0.0);
    assert!((edge.bbox.w - 0.2).abs() < 1e-6);
    assert!((edge.bbox.y + edge.bbox.h - 1.0).abs() < 1e-6);
}

#[test]
fn normalised_faces_pass_cores_validation() {
    for bbox in [
        [-50.0, -50.0, 10.0, 10.0],
        [190.0, 90.0, 40.0, 40.0],
        [0.0, 0.0, 200.0, 100.0],
    ] {
        let f = normalise(&raw(bbox), (200, 100));
        let result = FacesResult {
            faces: vec![DetectedFace {
                bbox: f.bbox,
                landmarks: f.landmarks,
                score: f.score,
                embedding: {
                    let mut v = vec![0.0; SFACE.dim];
                    v[0] = 1.0;
                    v
                },
            }],
            detector: ModelRef {
                id: DETECTOR_ID.into(),
                version: DETECTOR_VERSION.into(),
            },
            model: EmbedModelRef {
                id: SFACE.id.into(),
                version: SFACE.version.into(),
                dim: SFACE.dim,
            },
        };
        assert_eq!(result.validate(&SFACE), Ok(()), "{bbox:?} → {:?}", f.bbox);
    }
}

/// End to end with the real models — they are not downloaded in tests.
/// Run locally with the pinned files in a directory and a photo with at
/// least one face:
///
/// ```text
/// BYTEBURROW_WORKER_TEST_MODEL_DIR=/path/to/models \
/// BYTEBURROW_WORKER_TEST_FACE_IMAGE=/path/to/photo.jpg \
///   cargo test -p byteburrow-worker real_models -- --ignored
/// ```
///
/// The directory holds `face_detection_yunet_2023mar.onnx` and
/// `face_recognition_sface_2021dec.onnx` (verified against the pinned
/// digests, never fetched: the fetch fails the test).
#[test]
#[ignore = "needs the real model files (BYTEBURROW_WORKER_TEST_MODEL_DIR) and a photo"]
fn real_models_detect_and_embed_a_face() {
    let dir = std::env::var_os("BYTEBURROW_WORKER_TEST_MODEL_DIR").expect("model dir");
    let photo = std::env::var_os("BYTEBURROW_WORKER_TEST_FACE_IMAGE").expect("photo");
    let dir = PathBuf::from(dir);
    let no_fetch = |url: &str| -> anyhow::Result<Vec<u8>> { panic!("would download {url}") };
    let yunet = models::resolve(&models::YUNET, &dir, None, &no_fetch).expect("yunet");
    let sface = models::resolve(&models::SFACE, &dir, None, &no_fetch).expect("sface");
    let faces = Faces {
        detector: Detector::load(&yunet).expect("load yunet"),
        embedders: vec![Embedder::load(SFACE, &sface).expect("load sface")],
        max_pixels: 100_000_000,
    };
    let image = image::open(photo).expect("photo").to_rgb8();
    let embedder = &faces.embedders[0];

    let detected = faces.faces(&image, None, embedder).expect("detect");
    assert!(!detected.is_empty(), "no face found");
    let first = &detected[0];
    let norm: f32 = first.embedding.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-3 && first.score >= detect::SCORE_THRESHOLD);

    // The stored-faces path (a second model) embeds the same faces alike.
    let stored = detected
        .iter()
        .map(|f| StoredFace {
            bbox: f.bbox,
            landmarks: f.landmarks,
            score: f.score,
        })
        .collect();
    let again = faces.faces(&image, Some(stored), embedder).expect("embed");
    let sim: f32 = again[0]
        .embedding
        .iter()
        .zip(&first.embedding)
        .map(|(a, b)| a * b)
        .sum();
    assert!(sim > 0.99, "same face, same model: {sim}");

    // A slightly scaled copy of the photo is still the same person.
    let (w, h) = image.dimensions();
    let smaller = image::imageops::resize(
        &image,
        w * 9 / 10,
        h * 9 / 10,
        image::imageops::FilterType::Triangle,
    );
    let other = faces
        .faces(&smaller, None, embedder)
        .expect("detect smaller");
    let best = other
        .iter()
        .map(|f| {
            f.embedding
                .iter()
                .zip(&first.embedding)
                .map(|(a, b)| a * b)
                .sum::<f32>()
        })
        .fold(f32::MIN, f32::max);
    assert!(best >= 0.363, "SFace's same-person threshold: {best}");
}
