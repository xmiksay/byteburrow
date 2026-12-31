//! Integration tests for the contacts/faces management API (issues #26/#27):
//! contact CRUD, detected-face listing with per-user visibility, the human
//! assignment + confirm step, and the queued backfill re-match endpoint.
//!
//! Re-matches (queued by the confirm endpoints and the explicit `POST
//! /rematch`) are durable `face_rematch` tasks (ADR 0010 decision 6); here
//! nothing runs them — the re-match itself runs over every face of the
//! active model, so its suites use scratch databases
//! (`face_matching_integration.rs`).

use crate::common;
use common::{runtime, test_db};
use uuid::Uuid;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use byteburrow::auth::Auth;
use byteburrow::config::Config;
use byteburrow::entity::{contact, face, group, meta, user};
use byteburrow::face::SFACE;
use byteburrow::web::{AppState, face as face_web};
use minijinja::Environment;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tower::ServiceExt;

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Unique suffix so parallel tests don't collide on unique columns.
/// Time-based (not a plain counter) so separate runs/processes against the
/// shared scratch database can't repeat a name — leftover rows from an
/// earlier run would otherwise collide on contact names and make re-match
/// scopes sweep another run's faces.
fn uniq() -> u32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    nanos.wrapping_add(COUNTER.fetch_add(1, Ordering::Relaxed))
}

async fn make_user(db: &DatabaseConnection, tag: &str, admin: bool) -> user::Model {
    let name = format!("fm_{tag}_{}", uniq());
    user::ActiveModel {
        name: Set(name.clone()),
        description: Set(None),
        username: Set(name),
        password: Set(Auth::hash_password_sync("pw").expect("hash password")),
        enabled: Set(true),
        admin: Set(admin),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert user")
}

async fn make_group(db: &DatabaseConnection) -> group::Model {
    group::ActiveModel {
        name: Set(format!("fm_group_{}", uniq())),
        description: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert group")
}

async fn make_contact_direct(db: &DatabaseConnection, name: &str) -> contact::Model {
    contact::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert contact")
}

/// Insert an unconfirmed, unpinned face with an SFace embedding.
async fn make_face(
    db: &DatabaseConnection,
    hash: &[u8],
    face_index: i16,
    embedding: &[f32],
) -> face::Model {
    let f = common::face::insert(db, hash, face_index, Default::default()).await;
    common::face::embed(db, f.id, &SFACE, embedding).await;
    f
}

async fn make_meta(db: &DatabaseConnection, hash: &[u8]) -> meta::Model {
    meta::ActiveModel {
        hash: Set(hash.to_vec()),
        tags: Set(vec![]),
        keywords: Set(vec![]),
        custom: Set(json!({})),
    }
    .insert(db)
    .await
    .expect("insert meta")
}

async fn face_row(db: &DatabaseConnection, id: Uuid) -> face::Model {
    face::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("query face")
        .expect("face row exists")
}

async fn meta_face_embeddings(db: &DatabaseConnection, hash: &[u8]) -> Value {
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

async fn bearer_token(db: &DatabaseConnection, user: user::Model) -> String {
    Auth::new(user)
        .create_token(db, None, None)
        .await
        .expect("create token")
}

fn make_app_state(db: DatabaseConnection) -> Arc<AppState> {
    Arc::new(AppState {
        db,
        config: (*Config::get()).clone(),
        jinja: Environment::new(),
        notify_reload: std::sync::Arc::new(tokio::sync::Notify::new()),
        workers: Default::default(),
    })
}

/// One JSON API call through the mounted face router; returns status + body.
async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .uri(uri)
        .method(method)
        .header("Authorization", format!("Bearer {token}"));

    let req = match body {
        Some(v) => builder
            .header("Content-Type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };

    let res = app.clone().oneshot(req).await.expect("call router");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("read body");
    let json: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json)
}

/// Extract the listed face ids out of a paginated `/refs` response.
fn listed_ids(body: &Value) -> Vec<Uuid> {
    body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .filter_map(|r| common::json_uuid(&r["id"]))
        .collect()
}

/// Walk every page of `/refs` and collect all face ids. A shared scratch DB
/// accumulates face rows across runs, so freshly inserted fixtures (random
/// UUID hashes, ordered anywhere in the list) need not be on the default
/// first page.
async fn all_ref_ids(app: &axum::Router, token: &str, query: &str) -> Vec<Uuid> {
    let mut ids = Vec::new();
    let mut page = 1u64;
    loop {
        let uri = if query.is_empty() {
            format!("/refs?page={page}")
        } else {
            format!("/refs?{query}&page={page}")
        };
        let (st, body) = call(app, "GET", &uri, token, None).await;
        assert_eq!(st, StatusCode::OK, "uri={uri} body: {body}");
        let items = body["items"].as_array().expect("items array").clone();
        let total_pages = body["total_pages"].as_u64().expect("total_pages field");
        ids.extend(items.iter().filter_map(|r| common::json_uuid(&r["id"])));
        if page >= total_pages || items.is_empty() {
            break;
        }
        page += 1;
    }
    ids
}

#[test]
fn contact_crud_lifecycle() {
    runtime().block_on(async {
        let db = test_db().await;
        let admin = make_user(db, "admin", true).await;
        let pleb = make_user(db, "pleb", false).await;
        let admin_token = bearer_token(db, admin).await;
        let pleb_token = bearer_token(db, pleb).await;
        let app = face_web::router().with_state(make_app_state(db.clone()));

        let name = format!("fm-contact-{}", uniq());

        // Mutations are admin-only.
        let (st, _) = call(
            &app,
            "POST",
            "/contacts",
            &pleb_token,
            Some(json!({ "name": name })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // Admin creates.
        let (st, body) = call(
            &app,
            "POST",
            "/contacts",
            &admin_token,
            Some(json!({ "name": name })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "body: {body}");
        let id = common::json_uuid(&body["id"]).expect("contact id");
        assert_eq!(body["name"].as_str(), Some(name.as_str()));

        // Duplicate name conflicts.
        let (st, _) = call(
            &app,
            "POST",
            "/contacts",
            &admin_token,
            Some(json!({ "name": name })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);

        // Whitespace-only name rejected.
        let (st, _) = call(
            &app,
            "POST",
            "/contacts",
            &admin_token,
            Some(json!({ "name": "   " })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Rename to a fresh name works.
        let new_name = format!("{name}-renamed");
        let (st, _) = call(
            &app,
            "PUT",
            &format!("/contacts/{id}"),
            &admin_token,
            Some(json!({ "name": new_name })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // Rename onto a taken name conflicts.
        let name2 = format!("fm-contact2-{}", uniq());
        let (_, body2) = call(
            &app,
            "POST",
            "/contacts",
            &admin_token,
            Some(json!({ "name": name2 })),
        )
        .await;
        let id2 = common::json_uuid(&body2["id"]).expect("second contact id");
        let (st, _) = call(
            &app,
            "PUT",
            &format!("/contacts/{id2}"),
            &admin_token,
            Some(json!({ "name": new_name })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);

        // Delete + 404 afterwards.
        let (st, _) = call(
            &app,
            "DELETE",
            &format!("/contacts/{id2}"),
            &admin_token,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let (st, _) = call(
            &app,
            "PUT",
            &format!("/contacts/{id2}"),
            &admin_token,
            Some(json!({ "name": "gone" })),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // Anyone authenticated can list; the renamed contact is there with counts.
        let (st, body) = call(&app, "GET", "/contacts", &pleb_token, None).await;
        assert_eq!(st, StatusCode::OK);
        let me = body
            .as_array()
            .expect("contacts array")
            .iter()
            .find(|c| common::json_uuid(&c["id"]) == Some(id))
            .expect("renamed contact in list");
        assert_eq!(me["name"].as_str(), Some(new_name.as_str()));
        assert_eq!(me["confirmed_faces"].as_i64(), Some(0));
        assert_eq!(me["total_faces"].as_i64(), Some(0));
    });
}

#[test]
fn face_refs_listing_respects_storage_access() {
    runtime().block_on(async {
        let db = test_db().await;
        let admin = make_user(db, "visadmin", true).await;
        let owner = make_user(db, "visowner", false).await;
        let outsider = make_user(db, "visout", false).await;
        let grp = make_group(db).await;
        let stor = common::storage_for(db, owner.id, grp.id).await;

        // hash_visible has an entry in the owner's storage; hash_hidden has none.
        let hash_visible = uuid::Uuid::new_v4().as_bytes().to_vec();
        let hash_hidden = uuid::Uuid::new_v4().as_bytes().to_vec();
        common::file_entry(db, &stor, owner.id, grp.id, Some(hash_visible.clone())).await;

        let e = common::face::vector(128, 0, 0.0);
        let f_visible = make_face(db, &hash_visible, 0, &e).await;
        let f_hidden = make_face(db, &hash_hidden, 0, &e).await;

        let owner_token = bearer_token(db, owner).await;
        let outsider_token = bearer_token(db, outsider).await;
        let admin_token = bearer_token(db, admin).await;
        let app = face_web::router().with_state(make_app_state(db.clone()));

        // Owner sees the accessible-hash face only.
        let ids = all_ref_ids(&app, &owner_token, "").await;
        assert!(ids.contains(&f_visible.id));
        assert!(
            !ids.contains(&f_hidden.id),
            "faces of inaccessible files must not be listed"
        );

        // A user with access to nothing sees an empty list.
        let ids = all_ref_ids(&app, &outsider_token, "").await;
        assert!(ids.is_empty());

        // Admin sees both.
        let ids = all_ref_ids(&app, &admin_token, "").await;
        assert!(ids.contains(&f_visible.id));
        assert!(ids.contains(&f_hidden.id));

        // The unassigned filter keeps the review queue shape.
        let ids = all_ref_ids(&app, &admin_token, "unassigned=true").await;
        assert!(ids.contains(&f_visible.id));

        // Filtering by contact narrows to labeled faces (none of ours).
        let (st, body) = call(
            &app,
            "GET",
            &format!("/refs?contact_id={}", uuid::Uuid::now_v7()),
            &admin_token,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(!listed_ids(&body).contains(&f_visible.id));
    });
}

#[test]
fn confirm_withdrawal_and_assignment_clear_semantics() {
    runtime().block_on(async {
        let db = test_db().await;
        let admin = make_user(db, "wadmin", true).await;
        let pleb = make_user(db, "wpleb", false).await;
        let token = bearer_token(db, admin).await;
        let pleb_token = bearer_token(db, pleb).await;
        let app = face_web::router().with_state(make_app_state(db.clone()));

        let contact = make_contact_direct(db, &format!("fm-bob-{}", uniq())).await;
        let hash = uuid::Uuid::new_v4().as_bytes().to_vec();
        make_meta(db, &hash).await;

        let face0 = make_face(db, &hash, 0, &common::face::vector(128, 0, 0.0)).await;
        let face1 = make_face(db, &hash, 1, &common::face::vector(128, 2, 0.0)).await;

        // Confirming requires a contact one way or another.
        let (st, _) = call(
            &app,
            "POST",
            &format!("/refs/{}/confirm", face0.id),
            &token,
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Unknown face / unknown contact.
        let (st, _) = call(
            &app,
            "POST",
            &format!("/refs/{}/confirm", uuid::Uuid::now_v7()),
            &token,
            Some(json!({ "contact_id": contact.id })),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (st, _) = call(
            &app,
            "POST",
            &format!("/refs/{}/confirm", face0.id),
            &token,
            Some(json!({ "contact_id": uuid::Uuid::now_v7() })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Confirm both faces, then withdraw the first: the label is kept as a
        // pinned human label, only exemplar status is dropped.
        for f in [&face0, &face1] {
            let (st, _) = call(
                &app,
                "POST",
                &format!("/refs/{}/confirm", f.id),
                &token,
                Some(json!({ "contact_id": contact.id })),
            )
            .await;
            assert_eq!(st, StatusCode::OK);
        }
        let (st, _) = call(
            &app,
            "DELETE",
            &format!("/refs/{}/confirm", face0.id),
            &token,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let f0 = face_row(db, face0.id).await;
        assert!(!f0.confirmed, "exemplar status withdrawn");
        assert!(f0.pinned, "human label stays pinned");
        assert_eq!(f0.contact_id, Some(contact.id));

        // Clearing the label of a confirmed face unconfirms it (an exemplar
        // without a contact is meaningless) and unpins it.
        let (st, _) = call(
            &app,
            "PUT",
            &format!("/refs/{}/assignment", face1.id),
            &token,
            Some(json!({ "contact_id": null })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let f1 = face_row(db, face1.id).await;
        assert_eq!(f1.contact_id, None);
        assert!(!f1.confirmed, "clearing the label must unconfirm");
        assert!(!f1.pinned);

        // A plain human assignment pins the label and syncs meta.
        let (st, body) = call(
            &app,
            "PUT",
            &format!("/refs/{}/assignment", face1.id),
            &token,
            Some(json!({ "contact_id": contact.id })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "body: {body}");
        let f1 = face_row(db, face1.id).await;
        assert_eq!(f1.contact_id, Some(contact.id));
        assert!(f1.pinned);
        assert!(!f1.confirmed, "assignment alone does not confirm");
        assert_eq!(
            meta_face_embeddings(db, &hash).await,
            json!([contact.id, contact.id])
        );

        // A non-admin who reaches no file with the face does not see it:
        // 404, like a missing face (#109).
        let (st, _) = call(
            &app,
            "PUT",
            &format!("/refs/{}/assignment", face1.id),
            &pleb_token,
            Some(json!({ "contact_id": null })),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (st, _) = call(&app, "POST", "/rematch", &pleb_token, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    });
}

/// Deleting a contact keeps its faces: they go back to the machine's pool
/// (no label, neither confirmed nor pinned) and the file meta forgets it.
#[test]
fn deleting_a_contact_returns_its_faces_to_the_pool() {
    runtime().block_on(async {
        let db = test_db().await;
        let admin = make_user(db, "deladmin", true).await;
        let token = bearer_token(db, admin).await;
        let app = face_web::router().with_state(make_app_state(db.clone()));
        let contact = make_contact_direct(db, &format!("fm-del-{}", uniq())).await;
        let hash = uuid::Uuid::new_v4().as_bytes().to_vec();
        make_meta(db, &hash).await;
        let f = make_face(db, &hash, 0, &common::face::vector(128, 3, 0.0)).await;
        let (st, _) = call(
            &app,
            "POST",
            &format!("/refs/{}/confirm", f.id),
            &token,
            Some(json!({ "contact_id": contact.id })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(meta_face_embeddings(db, &hash).await, json!([contact.id]));

        let (st, _) = call(
            &app,
            "DELETE",
            &format!("/contacts/{}", contact.id),
            &token,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let f = face_row(db, f.id).await;
        assert_eq!((f.contact_id, f.confirmed, f.pinned), (None, false, false));
        assert_eq!(meta_face_embeddings(db, &hash).await, json!([null]));
    });
}
