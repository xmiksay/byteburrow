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
fn core_defers_only_the_worker_kinds_a_live_worker_serves() {
    assert_eq!(claimable_core_kinds(&[]), CORE_KINDS.to_vec());
    // A live worker serving only some other kind (thumbnails, #119) does
    // not take metadata away from core; nor can a worker take a core kind.
    let other = ["thumbnails".to_string(), KIND_HASH.to_string()];
    assert_eq!(claimable_core_kinds(&other), CORE_KINDS.to_vec());
    let deferred = claimable_core_kinds(&[KIND_METADATA.to_string()]);
    assert!(!deferred.contains(&KIND_METADATA));
    for kind in [KIND_HASH, KIND_FACE_REMATCH, KIND_GEOCODE] {
        assert!(deferred.contains(&kind), "{kind} always stays in core");
    }
    // Thumbnails are a worker's only, worker or not (ADR 0010 decision 4).
    assert!(WORKER_KINDS.contains(&KIND_THUMBNAILS));
    assert!(!claimable_core_kinds(&[]).contains(&KIND_THUMBNAILS));
}

#[test]
fn thumbnails_are_wanted_for_common_images_by_name_or_bytes() {
    for path in [
        "a.jpg",
        "b.JPEG",
        "dir/c.png",
        "d.webp",
        "e.gif",
        "f.tif",
        "g.bmp",
    ] {
        assert!(wants_thumbnails(path, &[]), "{path}");
    }
    for path in [
        "h.heic", "i.cr2", "j.mp4", "k.pdf", "l.txt", "noext", "m.svg",
    ] {
        assert!(!wants_thumbnails(path, &[]), "{path}");
        assert!(!wants_thumbnails(path, b"plain text"), "{path}");
    }
    // Misnamed or extension-less: the magic bytes decide.
    let png = b"\x89PNG\r\n\x1a\n";
    let jpeg = b"\xff\xd8\xff\xe0";
    assert!(wants_thumbnails("noext", png) && wants_thumbnails("scan.dat", jpeg));
    assert!(!wants_thumbnails("noext", b"%PDF-1.7"));
}

#[test]
fn an_unthumbnailable_image_name_beats_tiff_bytes() {
    // Camera RAW files start with a TIFF header.
    for header in [&b"II*\0\x08\0\0\0"[..], &b"MM\0*\0\0\0\x08"[..]] {
        for path in ["i.cr2", "x.dng", "y.NEF", "z.arw", "p.pef", "h.heic"] {
            assert!(!wants_thumbnails(path, header), "{path}");
        }
        assert!(wants_thumbnails("noext", header));
        assert!(wants_thumbnails("scan.dat", header));
        assert!(wants_thumbnails("t.tiff", header));
    }
}
