
use super::*;
use crate::entity::contact;
use crate::face_match::floats_to_bytes;
use crate::test_support::{runtime, test_db};
use chrono::{FixedOffset, Utc};
use sea_orm::EntityTrait;

/// The rematch pass operates on the whole `face_reference` table (a
/// `scope = None` pass re-decides every suggestion in the DB), and cargo
/// runs tests in parallel against one shared database. Serialise these
/// tests so one test's global pass can't sweep another's fixtures
/// mid-assert.
static SEQUENTIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Every test isolates itself with a unique model identity + hash prefix
/// (contact ids come from the DB), because `rematch_unconfirmed_faces` operates on the whole
/// `face_reference` table (like the production job would).
fn uniq() -> i32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i32
}

/// A contact with a DB-assigned id (never collides across tests or runs).
async fn make_contact(db: &DatabaseConnection, name: &str) -> i32 {
    contact::ActiveModel {
        name: Set(name.to_string()),
        created_at: Set(Utc::now().with_timezone(&FixedOffset::east_opt(0).unwrap())),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert contact")
    .id
}

#[allow(clippy::too_many_arguments)]
async fn insert_face(
    db: &DatabaseConnection,
    hash: &[u8],
    face_index: i16,
    contact_id: Option<i32>,
    embedding: &[f32],
    model_id: &str,
    confirmed: bool,
    pinned: bool,
) -> face_reference::Model {
    face_reference::ActiveModel {
        hash: Set(hash.to_vec()),
        face_index: Set(face_index),
        contact_id: Set(contact_id),
        bbox_x: Set(0),
        bbox_y: Set(0),
        bbox_w: Set(10),
        bbox_h: Set(10),
        embedding: Set(floats_to_bytes(embedding)),
        model_id: Set(model_id.to_string()),
        model_version: Set("1".to_string()),
        dim: Set(embedding.len() as i32),
        confirmed: Set(confirmed),
        pinned: Set(pinned),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert face_reference")
}

async fn insert_meta(db: &DatabaseConnection, hash: &[u8]) {
    meta::ActiveModel {
        hash: Set(hash.to_vec()),
        tags: Set(vec![]),
        keywords: Set(vec![]),
        custom: Set(serde_json::json!({})),
    }
    .insert(db)
    .await
    .expect("insert meta");
}

async fn face_by_id(db: &DatabaseConnection, id: i32) -> face_reference::Model {
    face_reference::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("query face")
        .expect("face row exists")
}

async fn face_embeddings_meta(db: &DatabaseConnection, hash: &[u8]) -> serde_json::Value {
    meta::Entity::find_by_id(hash.to_vec())
        .one(db)
        .await
        .expect("query meta")
        .expect("meta row exists")
        .custom
        .get("face_embeddings")
        .cloned()
        .expect("face_embeddings in meta.custom")
}

fn params() -> MatchParams {
    MatchParams {
        threshold: 0.8,
        margin: 0.05,
    }
}

/// The core #27 behavior: confirming an exemplar must retroactively
/// assign already-processed faces and rewrite the file's meta.
#[test]
fn rematch_assigns_existing_faces_after_confirmation() {
    let _guard = SEQUENTIAL.lock().unwrap_or_else(|e| e.into_inner());
    runtime().block_on(async {
        let db = test_db().await;
        let n = uniq();
        let model = format!("rematch-assign-{n}");
        let contact_id = make_contact(db, "Rematch Assign").await;
        let hash = format!("rematch-assign-{n}").into_bytes();

        // Confirmed exemplar: unit vector along axis 0.
        let mut exemplar = vec![0.0f32; 64];
        exemplar[0] = 1.0;
        insert_face(
            db,
            &hash,
            0,
            Some(contact_id),
            &exemplar,
            &model,
            true,
            true,
        )
        .await;

        // An already-processed face close to the exemplar, still unassigned.
        let mut query = exemplar.clone();
        query[0] = 0.99;
        query[1] = 0.01;
        let candidate = insert_face(db, &hash, 1, None, &query, &model, false, false).await;
        insert_meta(db, &hash).await;

        let outcome =
            rematch_unconfirmed_faces(db, params(), Some((model.clone(), "1".to_string())))
                .await
                .expect("rematch");

        assert_eq!(outcome.assigned, 1, "one suggestion must be assigned");
        assert_eq!(outcome.metas_updated, 1);

        let updated = face_by_id(db, candidate.id).await;
        assert_eq!(updated.contact_id, Some(contact_id));

        // meta.custom["face_embeddings"]: face 0 (the exemplar itself) and
        // face 1 both point at the contact.
        let arr = face_embeddings_meta(db, &hash).await;
        assert_eq!(
            arr,
            serde_json::json!([contact_id, contact_id]),
            "meta array must reflect the new assignment"
        );
    });
}

/// Human labels (`pinned`) must survive re-matching — the reason the
/// column exists.
#[test]
fn rematch_never_overwrites_pinned_labels() {
    let _guard = SEQUENTIAL.lock().unwrap_or_else(|e| e.into_inner());
    runtime().block_on(async {
        let db = test_db().await;
        let n = uniq();
        let model = format!("rematch-pinned-{n}");
        let alice = make_contact(db, "Pinned Alice").await;
        let bob = make_contact(db, "Pinned Bob").await;
        let hash = format!("rematch-pinned-{n}").into_bytes();

        // Alice's confirmed exemplar.
        let mut exemplar = vec![0.0f32; 64];
        exemplar[0] = 1.0;
        insert_face(db, &hash, 0, Some(alice), &exemplar, &model, true, true).await;

        // A human pinned this face to Bob even though it is closest to
        // Alice's exemplar — the re-match must not touch it.
        let mut near_alice = exemplar.clone();
        near_alice[0] = 0.99;
        near_alice[1] = 0.01;
        let pinned = insert_face(db, &hash, 1, Some(bob), &near_alice, &model, false, true).await;
        insert_meta(db, &hash).await;

        let outcome = rematch_unconfirmed_faces(db, params(), Some((model, "1".to_string())))
            .await
            .expect("rematch");

        assert_eq!(outcome.considered, 0, "pinned faces are not candidates");
        let unchanged = face_by_id(db, pinned.id).await;
        assert_eq!(unchanged.contact_id, Some(bob));
        assert!(unchanged.pinned);
    });
}

/// When the pool shrinks (exemplar withdrawn / contact deleted), stale
/// suggestions are withdrawn: contact_id cleared, meta array updated.
#[test]
fn rematch_clears_stale_suggestions() {
    let _guard = SEQUENTIAL.lock().unwrap_or_else(|e| e.into_inner());
    runtime().block_on(async {
        let db = test_db().await;
        let n = uniq();
        let model = format!("rematch-clear-{n}");
        let alice = make_contact(db, "Clear Alice").await;
        let hash = format!("rematch-clear-{n}").into_bytes();

        // Exemplar: axis 0. Query: far away (below threshold).
        let mut exemplar = vec![0.0f32; 64];
        exemplar[0] = 1.0;
        insert_face(db, &hash, 0, Some(alice), &exemplar, &model, true, true).await;

        // A stale suggestion pointing at Alice that no longer clears the
        // threshold — e.g. left over from a different exemplar.
        let mut far = vec![0.0f32; 64];
        far[1] = 1.0; // orthogonal ⇒ similarity 0
        let stale = insert_face(db, &hash, 1, Some(alice), &far, &model, false, false).await;
        insert_meta(db, &hash).await;

        let outcome = rematch_unconfirmed_faces(db, params(), Some((model, "1".to_string())))
            .await
            .expect("rematch");

        assert_eq!(outcome.cleared, 1);
        let updated = face_by_id(db, stale.id).await;
        assert_eq!(updated.contact_id, None);

        let arr = face_embeddings_meta(db, &hash).await;
        assert_eq!(arr, serde_json::json!([alice, null]));
    });
}

/// Faces from an embedding model with no exemplars cannot be re-decided
/// and are skipped (kept as-is) instead of being cleared.
#[test]
fn rematch_skips_models_without_exemplars() {
    let _guard = SEQUENTIAL.lock().unwrap_or_else(|e| e.into_inner());
    runtime().block_on(async {
        let db = test_db().await;
        let n = uniq();
        let pool_model = format!("rematch-skip-pool-{n}");
        let other_model = format!("rematch-skip-other-{n}");
        let alice = make_contact(db, "Skip Alice").await;
        let hash = format!("rematch-skip-{n}").into_bytes();

        // Pool exemplar in pool_model.
        let mut exemplar = vec![0.0f32; 64];
        exemplar[0] = 1.0;
        insert_face(
            db,
            &hash,
            0,
            Some(alice),
            &exemplar,
            &pool_model,
            true,
            true,
        )
        .await;

        // A suggestion in other_model (no exemplars there), carrying a
        // label that must survive untouched.
        let mut v = vec![0.0f32; 64];
        v[2] = 1.0;
        let foreign = insert_face(db, &hash, 1, Some(alice), &v, &other_model, false, false).await;

        let outcome = rematch_unconfirmed_faces(db, params(), None)
            .await
            .expect("rematch");

        assert!(outcome.skipped >= 1, "foreign-model face must be skipped");
        let unchanged = face_by_id(db, foreign.id).await;
        assert_eq!(unchanged.contact_id, Some(alice));
    });
}
