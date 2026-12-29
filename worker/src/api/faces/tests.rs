use super::*;
use crate::api::{Envelope, TaskResult};

fn unit(dim: usize) -> Vec<f32> {
    let mut v = vec![0.0; dim];
    v[0] = 1.0;
    v
}

fn face() -> DetectedFace {
    DetectedFace {
        bbox: BBox {
            x: 0.1,
            y: 0.2,
            w: 0.3,
            h: 0.4,
        },
        landmarks: [[0.2, 0.3]; 5],
        score: 0.95,
        embedding: unit(SFACE.dim),
    }
}

fn result(faces: Vec<DetectedFace>) -> FacesResult {
    FacesResult {
        faces,
        detector: ModelRef {
            id: DETECTOR_ID.into(),
            version: DETECTOR_VERSION.into(),
        },
        model: EmbedModelRef {
            id: SFACE.id.into(),
            version: SFACE.version.into(),
            dim: SFACE.dim,
        },
    }
}

#[test]
fn a_valid_result_and_an_empty_one_pass() {
    assert_eq!(result(vec![face()]).validate(&SFACE), Ok(()));
    assert_eq!(result(vec![]).validate(&SFACE), Ok(()));
}

#[test]
fn bad_results_are_refused() {
    let mutate = |f: fn(&mut DetectedFace)| {
        let mut face = face();
        f(&mut face);
        result(vec![face]).validate(&SFACE)
    };
    assert!(
        mutate(|f| {
            f.embedding.pop();
        })
        .is_err()
    );
    assert!(mutate(|f| f.embedding[1] = f32::NAN).is_err());
    assert!(mutate(|f| f.embedding[0] = 2.0).is_err(), "not unit length");
    assert!(mutate(|f| f.bbox.x = -0.1).is_err());
    assert!(mutate(|f| f.bbox.w = 0.95).is_err(), "past the right edge");
    assert!(mutate(|f| f.bbox.h = 0.0).is_err());
    assert!(mutate(|f| f.bbox.y = f32::INFINITY).is_err());
    assert!(mutate(|f| f.landmarks[2][1] = 1.5).is_err());
    assert!(mutate(|f| f.score = 1.5).is_err());

    let too_many = result(vec![face(); MAX_FACES + 1]);
    assert!(too_many.validate(&SFACE).is_err());
    assert!(
        result(vec![face()]).validate(&FACEONNX).is_err(),
        "another model's task"
    );
    let mut bad_detector = result(vec![]);
    bad_detector.detector.id = "Robert'); DROP TABLE face;--".into();
    assert!(bad_detector.validate(&SFACE).is_err());
}

#[test]
fn models_are_known_by_key_and_announced_in_the_hello() {
    assert_eq!(face_model_by_key("sface/2021dec"), Some(SFACE));
    assert_eq!(face_model("faceonnx-recognition-resnet27"), Some(FACEONNX));
    assert_eq!(face_model_by_key("sface/1"), None);
    let hello = announce_face_models(&[SFACE, FACEONNX]);
    assert_eq!(
        hello,
        serde_json::json!({"faces": ["sface/2021dec", "faceonnx-recognition-resnet27/1"]})
    );
    assert_eq!(announced_face_models(Some(&hello)), vec![SFACE, FACEONNX]);
    let unknown = serde_json::json!({"faces": ["other/1", 7]});
    assert!(announced_face_models(Some(&unknown)).is_empty());
    assert!(announced_face_models(None).is_empty());
    for m in FACE_MODELS {
        assert!(identity_ok(m.id) && identity_ok(m.version), "{m:?}");
    }
}

#[test]
fn the_result_is_tagged_faces() {
    let wire = serde_json::to_value(Envelope::new(TaskResult::Faces(result(vec![])))).unwrap();
    assert_eq!(wire["kind"], "faces");
    assert_eq!(wire["model"]["dim"], 128);
    assert_eq!(wire["faces"], serde_json::json!([]));
    let back: Envelope<TaskResult> = serde_json::from_value(wire).unwrap();
    assert_eq!(back.msg, TaskResult::Faces(result(vec![])));
}

#[test]
fn params_round_trip_with_and_without_stored_faces() {
    let bare = FacesParams {
        model_id: "sface".into(),
        model_version: "2021dec".into(),
        faces: None,
    };
    let wire = serde_json::to_value(&bare).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({"model_id": "sface", "model_version": "2021dec"})
    );
    let stored = FacesParams {
        faces: Some(vec![StoredFace {
            bbox: face().bbox,
            landmarks: face().landmarks,
            score: 0.9,
        }]),
        ..bare
    };
    let back: FacesParams = serde_json::from_value(serde_json::to_value(&stored).unwrap()).unwrap();
    assert_eq!(back, stored);
}

#[test]
fn iou_of_boxes() {
    let b = |x: f32, w: f32| BBox {
        x,
        y: 0.0,
        w,
        h: 1.0,
    };
    assert_eq!(b(0.0, 1.0).iou(&b(0.0, 1.0)), 1.0);
    assert_eq!(b(0.0, 1.0).iou(&b(2.0, 1.0)), 0.0);
    assert!((b(0.0, 2.0).iou(&b(1.0, 2.0)) - 1.0 / 3.0).abs() < 1e-6);
    assert_eq!(b(0.0, 0.0).iou(&b(0.0, 0.0)), 0.0, "degenerate");
}
