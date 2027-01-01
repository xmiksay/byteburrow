use super::*;

fn hello(ops: &[&str], capacity: u32, models: Option<serde_json::Value>) -> WorkerMessage {
    WorkerMessage::Hello {
        ops: ops.iter().map(|s| s.to_string()).collect(),
        capacity,
        worker_version: "1".into(),
        models,
        waits: 1,
        content_types: Default::default(),
    }
}

#[test]
fn hello_keeps_only_kinds_core_hands_to_workers() {
    let offer = accept_hello(hello(&["metadata", "hash", "x"], 3, None)).unwrap();
    assert_eq!(offer.kinds, [queue::KIND_METADATA]);
    assert_eq!(offer.capacity, 3);
    assert!(accept_hello(hello(&["metadata"], 0, None)).is_err());
    assert!(accept_hello(hello(&["metadata"], MAX_CAPACITY + 1, None)).is_err());
    assert!(
        accept_hello(WorkerMessage::Heartbeat {
            task_id: uuid::Uuid::nil()
        })
        .is_err()
    );
}

#[test]
fn faces_are_offered_only_with_a_known_model() {
    let none = accept_hello(hello(&["faces"], 1, None)).unwrap();
    assert!(none.kinds.is_empty() && none.face_models.is_empty());
    let unknown = serde_json::json!({"faces": ["arcface/9"]});
    assert!(
        accept_hello(hello(&["faces"], 1, Some(unknown)))
            .unwrap()
            .kinds
            .is_empty()
    );
    let sface = byteburrow_worker::api::announce_face_models(&[crate::face::SFACE]);
    let offer = accept_hello(hello(&["faces", "metadata"], 1, Some(sface))).unwrap();
    assert_eq!(offer.kinds, [queue::KIND_METADATA, queue::KIND_FACES]);
    assert_eq!(offer.face_models, ["sface/2021dec"]);
}

#[test]
fn messages_of_another_version_are_refused() {
    assert!(
        parse(r#"{"v":2,"type":"heartbeat","task_id":"00000000-0000-0000-0000-000000000000"}"#)
            .is_err()
    );
    assert!(
        parse(r#"{"v":3,"type":"heartbeat","task_id":"00000000-0000-0000-0000-000000000000"}"#)
            .is_ok()
    );
}

#[test]
fn the_wait_budget_holds_only_for_a_worker_running_analyze() {
    assert_eq!(
        accept_hello(hello(&["metadata"], 1, None)).unwrap().waits,
        0
    );
    let offer = accept_hello(hello(&["metadata", "analyze"], 1, None)).unwrap();
    assert_eq!(offer.waits, 1);
    let too_many = WorkerMessage::Hello {
        ops: vec!["analyze".into()],
        capacity: 1,
        worker_version: "1".into(),
        models: None,
        waits: MAX_CAPACITY + 1,
        content_types: Default::default(),
    };
    assert!(accept_hello(too_many).is_err());
}

fn with_types(ops: &[&str], types: &[&str]) -> WorkerMessage {
    let WorkerMessage::Hello {
        ops,
        capacity,
        worker_version,
        models,
        waits,
        ..
    } = hello(ops, 1, None)
    else {
        unreachable!("hello builds a hello");
    };
    let types = types.iter().map(|t| t.to_string()).collect();
    WorkerMessage::Hello {
        ops,
        capacity,
        worker_version,
        models,
        waits,
        content_types: [("thumbnails".to_string(), types)].into(),
    }
}

#[test]
fn thumbnail_types_count_only_for_a_worker_running_thumbnails() {
    let offer = accept_hello(with_types(
        &["thumbnails"],
        &["image/png", "audio/*", "image/png"],
    ))
    .expect("valid");
    assert_eq!(offer.thumbnail_types, ["audio/*", "image/png"]);
    assert_eq!(offer.kinds, [queue::KIND_THUMBNAILS]);
    let offer = accept_hello(with_types(&["metadata"], &["image/png"])).expect("valid");
    assert!(offer.thumbnail_types.is_empty());
}

#[test]
fn thumbnails_without_announced_types_are_not_offered() {
    for msg in [
        hello(&["thumbnails", "metadata"], 1, None),
        with_types(&["thumbnails", "metadata"], &[]),
    ] {
        let offer = accept_hello(msg).expect("valid");
        assert_eq!(offer.kinds, [queue::KIND_METADATA]);
        assert!(offer.thumbnail_types.is_empty());
    }
}

#[test]
fn a_hello_with_a_malformed_type_is_refused() {
    for bad in ["*/*", "image", "IMAGE/PNG", "image/png; q=1"] {
        assert!(
            accept_hello(with_types(&["thumbnails"], &[bad])).is_err(),
            "{bad}"
        );
    }
    let many: Vec<String> = (0..=byteburrow_worker::api::MAX_TYPE_PATTERNS)
        .map(|i| format!("image/x-{i}"))
        .collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert!(accept_hello(with_types(&["thumbnails"], &many)).is_err());
}
