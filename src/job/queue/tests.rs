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
fn rematch_scope_round_trips_params() {
    let params = json!({ "model_id": "arcface", "model_version": "1" });
    assert_eq!(
        rematch_scope(&params),
        Some(("arcface".to_string(), "1".to_string()))
    );
    assert_eq!(rematch_scope(&json!({})), None);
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
fn core_defers_only_the_worker_kinds_while_a_worker_is_alive() {
    assert_eq!(claimable_core_kinds(false), CORE_KINDS.to_vec());
    let deferred = claimable_core_kinds(true);
    assert!(!deferred.contains(&KIND_METADATA));
    for kind in [KIND_HASH, KIND_FACE_REMATCH, KIND_GEOCODE] {
        assert!(deferred.contains(&kind), "{kind} always stays in core");
    }
}
