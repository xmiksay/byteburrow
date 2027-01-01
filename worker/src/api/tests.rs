use super::*;
use serde_json::json;

#[test]
fn messages_carry_the_version_and_a_type_tag() {
    let hello = Envelope::new(WorkerMessage::Hello {
        ops: vec![KIND_METADATA.into()],
        capacity: 2,
        worker_version: "0.1.0".into(),
        models: None,
        waits: 0,
        content_types: BTreeMap::from([(
            KIND_THUMBNAILS.to_string(),
            vec!["image/png".to_string(), "audio/*".to_string()],
        )]),
    });
    let wire = serde_json::to_value(&hello).unwrap();
    assert_eq!(
        wire,
        json!({"v": 3, "type": "hello", "ops": ["metadata"], "capacity": 2,
               "worker_version": "0.1.0",
               "content_types": {"thumbnails": ["image/png", "audio/*"]}})
    );
    assert_eq!(
        serde_json::from_value::<Envelope<WorkerMessage>>(wire).unwrap(),
        hello
    );
}

#[test]
fn assignment_round_trips_without_path_or_hash() {
    let task_id = Uuid::from_u128(7);
    let msg = Envelope::new(CoreMessage::Assign(Assignment {
        task_id,
        kind: KIND_METADATA.into(),
        params: json!({}),
        content_type: "image/jpeg".into(),
        size: 10,
        name: Some("a.jpg".into()),
    }));
    let wire = serde_json::to_string(&msg).unwrap();
    assert!(wire.contains(r#""type":"assign""#), "{wire}");
    assert!(!wire.contains("path") && !wire.contains("hash"), "{wire}");
    assert_eq!(
        serde_json::from_str::<Envelope<CoreMessage>>(&wire).unwrap(),
        msg
    );
}

#[test]
fn results_are_tagged_by_kind() {
    let result = Envelope::new(TaskResult::Metadata(ExifMetadata {
        latitude: Some(1.5),
        ..Default::default()
    }));
    let wire = serde_json::to_value(&result).unwrap();
    assert_eq!(wire["kind"], "metadata");
    assert_eq!(wire["v"], PROTOCOL_VERSION);
    assert_eq!(
        serde_json::from_value::<Envelope<TaskResult>>(wire).unwrap(),
        result
    );
}

#[test]
fn no_thumbnails_is_a_json_result() {
    let wire = serde_json::to_value(Envelope::new(TaskResult::Thumbnails { none: true })).unwrap();
    assert_eq!(wire, json!({"v": 3, "kind": "thumbnails", "none": true}));
}

#[test]
fn unknown_types_are_rejected() {
    let bad = json!({"v": 3, "type": "launch_missiles"});
    assert!(serde_json::from_value::<Envelope<WorkerMessage>>(bad).is_err());
}

#[test]
fn thumbnail_contract() {
    assert!(is_raster_image("image/jpeg") && is_raster_image("image/gif"));
    assert!(!is_raster_image("image/heic") && !is_raster_image("image/svg+xml"));
    assert!(is_webp(b"RIFF\x10\0\0\0WEBPVP8 "));
    assert!(!is_webp(b"RIFF\x10\0\0\0WAVE") && !is_webp(b"RIFF"));
    let edges: Vec<u32> = THUMBNAIL_SIZES.iter().map(|(_, px)| *px).collect();
    assert!(edges.is_sorted(), "sizes ascend: {edges:?}");
}

#[test]
fn type_patterns_are_exact_types_or_a_whole_type() {
    for ok in [
        "image/svg+xml",
        "model/stl",
        "audio/*",
        "application/vnd.ms-excel",
    ] {
        assert!(is_type_pattern(ok), "{ok}");
    }
    let long = format!("image/{}", "x".repeat(MAX_TYPE_PATTERN_LEN));
    for bad in [
        "*/*",
        "*/png",
        "image",
        "image/",
        "/png",
        "Image/PNG",
        "image/p ng",
        "a/b/c",
        "image/*x",
        &long,
    ] {
        assert!(!is_type_pattern(bad), "{bad}");
    }
    assert!(type_matches("audio/*", "audio/flac"));
    assert!(!type_matches("audio/*", "audiox/flac") && !type_matches("audio/*", "audio"));
    assert!(type_matches("image/png", "image/png") && !type_matches("image/png", "image/pn"));
}

#[test]
fn a_hello_without_content_types_reads_as_none() {
    let wire = json!({"v": 3, "type": "hello", "ops": [], "capacity": 1,
                      "worker_version": "x"});
    let Envelope {
        msg: WorkerMessage::Hello { content_types, .. },
        ..
    } = serde_json::from_value::<Envelope<WorkerMessage>>(wire).unwrap()
    else {
        panic!("a hello");
    };
    assert!(content_types.is_empty());
}

#[test]
fn thumbnail_multipart_frames_every_part() {
    let body = thumbnail_multipart("XyZ", &[("mini", b"ab"), ("large", b"cd")]);
    let text = String::from_utf8(body).unwrap();
    assert!(text.starts_with("--XyZ\r\nContent-Disposition: form-data; name=\"mini\""));
    assert!(text.contains("Content-Type: image/webp\r\n\r\nab\r\n--XyZ\r\n"));
    assert!(text.ends_with("cd\r\n--XyZ--\r\n"), "{text}");
    assert_eq!(
        multipart_content_type("XyZ"),
        "multipart/form-data; boundary=XyZ"
    );
}

#[test]
fn data_paths() {
    let id = Uuid::from_u128(1);
    assert_eq!(content_path(id), format!("/api/worker/tasks/{id}/content"));
    assert_eq!(result_path(id), format!("/api/worker/tasks/{id}/result"));
}
