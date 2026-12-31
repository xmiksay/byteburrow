use super::*;

#[test]
fn backoff_doubles_from_thirty_seconds_and_caps_at_an_hour() {
    assert_eq!(backoff_secs(1), 30);
    assert_eq!(backoff_secs(2), 60);
    assert_eq!(backoff_secs(3), 120);
    assert_eq!(backoff_secs(8), 3600);
    assert_eq!(backoff_secs(i32::MAX), 3600);
    // Defensive: a zero/negative count never yields less than the base.
    assert_eq!(backoff_secs(0), 30);
    assert_eq!(backoff_secs(-4), 30);
}

#[test]
fn rehash_params_change_with_the_file_stat_only() {
    let t = DateTime::from_timestamp(1_700_000_000, 123_456_789).unwrap();
    assert_eq!(
        rehash_params(Uuid::from_u128(7), 10, t),
        rehash_params(Uuid::from_u128(7), 10, t)
    );
    assert_eq!(
        rehash_params(Uuid::from_u128(7), 10, t)["mtime"],
        json!(1_700_000_000_123_456_i64)
    );
    assert_ne!(
        rehash_params(Uuid::from_u128(7), 10, t),
        rehash_params(Uuid::from_u128(7), 11, t)
    );
    assert_ne!(
        rehash_params(Uuid::from_u128(7), 10, t),
        rehash_params(
            Uuid::from_u128(7),
            10,
            t + chrono::Duration::microseconds(1)
        )
    );
}

#[test]
fn core_defers_only_the_worker_kinds_a_live_worker_serves() {
    assert_eq!(claimable_core_kinds(&[]), CORE_KINDS.to_vec());
    // A live worker serving only some other kind (thumbnails, #119) does
    // not take metadata away from core; nor can a worker take a core kind.
    let other = ["thumbnails".to_string(), KIND_HASH.to_string()];
    assert_eq!(claimable_core_kinds(&other), CORE_KINDS.to_vec());
    let deferred = claimable_core_kinds(&[KIND_METADATA.to_string()]);
    assert!(!deferred.contains(&KIND_METADATA));
    for kind in [
        KIND_HASH,
        KIND_FACE_REMATCH,
        KIND_FACE_CLUSTER,
        KIND_FACE_BACKFILL,
        KIND_ANALYZE_BACKFILL,
        KIND_AUDIO_META_BACKFILL,
        KIND_THUMBNAILS_BACKFILL,
        KIND_GEOCODE,
    ] {
        assert!(deferred.contains(&kind), "{kind} always stays in core");
    }
    // `audio_meta` (#99) falls back to core like `metadata`, independently.
    assert!(deferred.contains(&KIND_AUDIO_META));
    let audio = claimable_core_kinds(&[KIND_AUDIO_META.to_string()]);
    assert!(!audio.contains(&KIND_AUDIO_META) && audio.contains(&KIND_METADATA));
    // Thumbnails are a worker's only, worker or not (ADR 0010 decision 4).
    assert!(WORKER_KINDS.contains(&KIND_THUMBNAILS));
    assert!(!claimable_core_kinds(&[]).contains(&KIND_THUMBNAILS));
    // So are faces (#120): core never runs a model.
    assert!(WORKER_KINDS.contains(&KIND_FACES));
    let all: Vec<String> = WORKER_KINDS.iter().map(|k| k.to_string()).collect();
    for served in [&[][..], &all[..]] {
        assert!(!claimable_core_kinds(served).contains(&KIND_FACES));
    }
    assert!(!CORE_KINDS.contains(&KIND_FACES));
    // And analyze (#121): colours and keywords are a worker's only.
    assert!(WORKER_KINDS.contains(&KIND_ANALYZE));
    for served in [&[][..], &all[..]] {
        assert!(!claimable_core_kinds(served).contains(&KIND_ANALYZE));
    }
}

#[test]
fn a_faces_task_is_keyed_by_its_model() {
    let key = crate::face::SFACE.key();
    assert_eq!(faces_model(&key), Some(crate::face::SFACE));
    assert_eq!(faces_model(""), None);
}
