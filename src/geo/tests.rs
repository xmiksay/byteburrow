
use super::*;

#[test]
fn parses_google_geocoding_shape() {
    let body = serde_json::json!({
        "results": [
            { "formatted_address": "Pl. de la Comédie, 1204 Genève, Switzerland" }
        ],
        "status": "OK"
    });
    assert_eq!(
        parse_place(&body).as_deref(),
        Some("Pl. de la Comédie, 1204 Genève, Switzerland")
    );
}

#[test]
fn parses_nominatim_shape() {
    let body = serde_json::json!({ "display_name": "Geneva, Switzerland" });
    assert_eq!(parse_place(&body).as_deref(), Some("Geneva, Switzerland"));
}

#[test]
fn empty_results_yield_none() {
    assert_eq!(parse_place(&serde_json::json!({ "results": [] })), None);
    assert_eq!(parse_place(&serde_json::json!({})), None);
}

#[test]
fn google_shape_wins_over_nominatim_fields_when_both_present() {
    // A provider that mimics both shapes: formatted_address is the
    // canonical Google field, so it takes precedence.
    let body = serde_json::json!({
        "display_name": "coarse",
        "results": [{ "formatted_address": "fine" }]
    });
    assert_eq!(parse_place(&body).as_deref(), Some("fine"));
}

#[test]
fn build_url_substitutes_placeholders() {
    let url = build_url(
        "https://maps.example/geocode?latlng={lat},{lng}&key={key}",
        &SecretString::from("K1"),
        46.2,
        6.15,
    )
    .unwrap();
    assert_eq!(
        url.expose_secret(),
        "https://maps.example/geocode?latlng=46.2,6.15&key=K1"
    );
}

#[test]
fn build_url_allows_keyless_templates_for_self_hosted_providers() {
    let url = build_url(
        "https://nominatim.local/reverse?lat={lat}&lon={lng}&format=json",
        &SecretString::default(),
        1.0,
        2.0,
    );
    assert!(url.is_some());
}

#[test]
fn build_url_disabled_cases() {
    // Empty template: the whole feature is off.
    assert!(build_url("", &SecretString::from("K"), 1.0, 2.0).is_none());
    // Keyed template without a key: Google would reject it anyway.
    assert!(build_url("https://x/?key={key}", &SecretString::default(), 1.0, 2.0).is_none());
}

#[test]
fn cache_key_rounds_nearby_coordinates_together() {
    assert_eq!(cache_key(46.20441, 6.14316), cache_key(46.20442, 6.14317));
    // ~1 km apart (3 decimal places differ) is a different key.
    assert_ne!(cache_key(46.2044, 6.1431), cache_key(46.2154, 6.1431));
}

// ── DB-backed tests against a local mock geocoder ──────────────────
mod db {
    use super::*;
    use crate::test_support::{runtime, test_db};

    /// Unique per-run suffix: coordinates and hashes must not collide
    /// with leftovers from other runs, and the process-wide place cache
    /// must not leak another run's result for our coordinates.
    fn uniq() -> u32 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    }

    fn mock_config(base: String) -> Config {
        let mut config = Config::from_vars([
            ("BYTEBURROW__DATABASE_URL", "postgres://unused"),
            ("BYTEBURROW__SECRET_KEY", crate::config::TEST_SECRET_KEY),
            ("BYTEBURROW__REVERSE_GEOCODE_TIMEOUT", "5"),
        ])
        .expect("test config");
        config.reverse_geocode_url = base;
        config
    }

    async fn make_photo(
        db: &DatabaseConnection,
        hash: &[u8],
        lat: Option<f64>,
        lon: Option<f64>,
        place: Option<String>,
    ) {
        photo::ActiveModel {
            hash: Set(hash.to_vec()),
            latitude: Set(lat),
            longitude: Set(lon),
            date: Set(None),
            keywords: Set(vec![]),
            place: Set(place),
        }
        .insert(db)
        .await
        .expect("insert photo");
    }

    async fn place_of(db: &DatabaseConnection, hash: &[u8]) -> Option<String> {
        photo::Entity::find_by_id(hash.to_vec())
            .one(db)
            .await
            .expect("query photo")
            .expect("photo row exists")
            .place
    }

    #[test]
    fn backfill_and_inline_resolution_persist_places() {
        runtime().block_on(async {
            let db = test_db().await;

            // A local geocoder speaking the Nominatim shape.
            let app = axum::Router::new().route(
                "/reverse",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({
                        "display_name": "Mock City, Testland"
                    }))
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind mock geocoder");
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });

            let n = uniq();
            let lat = 1.0 + f64::from(n % 10_000) / 10_000.0;
            let lon = 2.0 + f64::from(n % 10_000) / 10_000.0;
            let config = mock_config(format!(
                "http://127.0.0.1:{port}/reverse?lat={{lat}}&lon={{lng}}&format=json"
            ));

            // Pending (coords, no place), already labeled, no GPS.
            let hash_pending = format!("geo-pending-{n}").into_bytes();
            let hash_labeled = format!("geo-labeled-{n}").into_bytes();
            let hash_nogps = format!("geo-nogps-{n}").into_bytes();
            make_photo(db, &hash_pending, Some(lat), Some(lon), None).await;
            make_photo(
                db,
                &hash_labeled,
                Some(lat),
                Some(lon),
                Some("Home".to_string()),
            )
            .await;
            make_photo(db, &hash_nogps, None, None, None).await;

            // Backfill: our pending row must be filled. The scratch DB
            // may hold other pending rows from earlier runs, so only the
            // lower bound is deterministic.
            let filled = backfill_photo_places(db, 10, &config)
                .await
                .expect("backfill");
            assert!(filled >= 1, "expected at least one place filled");
            assert_eq!(
                place_of(db, &hash_pending).await.as_deref(),
                Some("Mock City, Testland")
            );
            assert_eq!(
                place_of(db, &hash_labeled).await.as_deref(),
                Some("Home"),
                "already-labeled photos must not be overwritten"
            );
            assert_eq!(place_of(db, &hash_nogps).await, None);

            // Inline resolution path (metadata extraction): same result.
            let hash_inline = format!("geo-inline-{n}").into_bytes();
            make_photo(db, &hash_inline, Some(lat), Some(lon), None).await;
            resolve_photo_place(db, &hash_inline, &config)
                .await
                .expect("inline resolve");
            assert_eq!(
                place_of(db, &hash_inline).await.as_deref(),
                Some("Mock City, Testland")
            );

            // Disabled provider (empty URL) is a no-op, never an error.
            // Distinct coordinates: the process-wide place cache is keyed
            // by coordinate, so reusing the earlier ones would hit the
            // cached "Mock City" result regardless of provider config.
            let hash_disabled = format!("geo-disabled-{n}").into_bytes();
            make_photo(db, &hash_disabled, Some(lat + 5.0), Some(lon + 5.0), None).await;
            let off = mock_config(String::new());
            resolve_photo_place(db, &hash_disabled, &off)
                .await
                .expect("disabled provider must not error");
            assert_eq!(place_of(db, &hash_disabled).await, None);
        });
    }
}
