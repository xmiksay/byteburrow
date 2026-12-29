use super::*;

#[test]
fn vector_literals_round_trip_floats() {
    assert_eq!(vector_literal(&[0.5, -1.0, 0.1]), "[0.5,-1,0.1]");
    assert_eq!(vector_literal(&[]), "[]");
}

#[test]
fn only_known_models_are_named_in_sql() {
    assert_eq!(
        model_literals(&SFACE).unwrap(),
        ("'sface'".to_string(), "'2021dec'".to_string())
    );
    let forged = FaceModel {
        id: "x' OR '1'='1",
        version: "1",
        dim: 3,
    };
    assert!(model_literals(&forged).is_err());
}

#[test]
fn index_names_follow_the_naming_rule_and_differ_per_model() {
    let a = index::index_name(&SFACE);
    let b = index::index_name(&FACEONNX);
    assert!(
        a.starts_with("idx_face_embedding_hnsw_") && a.len() == 40,
        "{a}"
    );
    assert_ne!(a, b);
    assert_eq!(
        index::indexed_expr(&SFACE, "e.embedding"),
        "(e.embedding::halfvec(128))"
    );
}

#[test]
fn settings_resolve_defaults_per_model_and_dedup_the_queue() {
    let s =
        FaceSettings::resolve("sface", "sface,faceonnx-recognition-resnet27", None, None).unwrap();
    assert_eq!(s.queued, vec![SFACE, FACEONNX]);
    assert_eq!(s.params, default_params(&SFACE));
    let o =
        FaceSettings::resolve("faceonnx-recognition-resnet27", "", Some(0.7), Some(0.0)).unwrap();
    assert_eq!(
        o.params,
        MatchParams {
            threshold: 0.7,
            margin: 0.0
        }
    );
    assert!(FaceSettings::resolve("unknown", "", None, None).is_err());
}

#[test]
fn the_queue_defaults_to_the_default_model() {
    // `serve` sets it once; unset, new images get SFace tasks.
    assert!(queued_models().contains(&SFACE));
}
