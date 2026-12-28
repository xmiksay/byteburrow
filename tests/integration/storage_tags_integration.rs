//! Integration tests for the entry tag-update endpoints (issue #12):
//! `PUT /api/storage/{id}/entries/tags?path=` for owners and share recipients.
//! Before this change these routes didn't exist server-side, so the frontend
//! calls silently fell through to the SPA fallback.
//!
//! Shares the process-lifetime runtime/DB setup pattern with the other
//! `*_integration.rs` files.

use crate::common;
use common::{runtime, test_db};
use uuid::Uuid;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use byteburrow::auth::Auth;
use byteburrow::config::Config;
use byteburrow::entity::entry::EntryType;
use byteburrow::entity::{entry, meta, shared, storage, user};
use byteburrow::web::AppState;
use minijinja::Environment;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tower::ServiceExt;

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Unique suffix so parallel tests don't collide on unique columns.
/// A tag id. `meta.tags` holds ids without an FK, so these need no tag rows.
fn tag(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn uniq() -> u32 {
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

async fn make_user(db: &DatabaseConnection, tag: &str, admin: bool) -> user::Model {
    let name = format!("st_{tag}_{}", uniq());
    user::ActiveModel {
        name: Set(name.clone()),
        description: Set(None),
        username: Set(name),
        password: Set(Auth::hash_password("pw").expect("hash password")),
        enabled: Set(true),
        admin: Set(admin),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert user")
}

async fn make_group(db: &DatabaseConnection) -> byteburrow::entity::group::Model {
    byteburrow::entity::group::ActiveModel {
        name: Set(format!("st_group_{}", uniq())),
        description: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert group")
}

/// A fresh storage root on disk: access through a share is checked to
/// resolve inside the share root, so the shared directory must exist.
fn storage_root() -> std::path::PathBuf {
    let root =
        std::env::temp_dir().join(format!("byteburrow_tags_{}_{}", std::process::id(), uniq()));
    std::fs::create_dir_all(&root).expect("create storage root");
    root
}

async fn make_storage(db: &DatabaseConnection, owner: Uuid, default_group: Uuid) -> storage::Model {
    storage::ActiveModel {
        name: Set(format!("st_storage_{}", uniq())),
        description: Set(None),
        path: Set(storage_root().to_string_lossy().into_owned()),
        default_user: Set(owner),
        default_group: Set(default_group),
        ignore_patterns: Set(String::new()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert storage")
}

/// Insert an entry, optionally already hashed (tags are content-addressed via
/// `meta`, keyed by the entry's hash).
async fn make_entry(
    db: &DatabaseConnection,
    storage_id: Uuid,
    owner: Uuid,
    owning_group: Uuid,
    hash: Option<Vec<u8>>,
) -> entry::Model {
    let now = chrono::Utc::now();
    entry::ActiveModel {
        storage_id: Set(storage_id),
        user_id: Set(owner),
        group_id: Set(owning_group),
        parent_id: Set(None),
        path: Set(format!("st_entry_{}", uniq())),
        hash: Set(hash),
        entry_type: Set(EntryType::File),
        notify: Set(false),
        size: Set(0),
        modified_at: Set(now),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert entry")
}

fn make_app_state(db: DatabaseConnection) -> Arc<AppState> {
    Arc::new(AppState {
        db,
        config: (*Config::get()).clone(),
        jinja: Environment::new(),
        notify_reload: std::sync::Arc::new(tokio::sync::Notify::new()),
    })
}

async fn body_string(res: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn bearer_token(db: &DatabaseConnection, user: user::Model) -> String {
    Auth::new(user)
        .create_token(db, None, None)
        .await
        .expect("create token")
}

#[test]
fn owner_can_update_tags_on_a_hashed_entry() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "owner", false).await;
        let grp = make_group(&db).await;
        let stor = make_storage(&db, owner.id, grp.id).await;
        let hash = uuid::Uuid::new_v4().as_bytes().to_vec();
        let ent = make_entry(&db, stor.id, owner.id, grp.id, Some(hash.clone())).await;

        let owner_token = bearer_token(&db, owner).await;
        let app = byteburrow::web::routes().with_state(make_app_state(db.clone()));

        let req = Request::builder()
            .uri(format!(
                "/api/storage/{}/entries/tags?path={}",
                stor.id, ent.path
            ))
            .method("PUT")
            .header("Authorization", format!("Bearer {owner_token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({ "tags": [tag(1), tag(2)] }).to_string(),
            ))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{}", body_string(res).await);

        let saved = meta::Entity::find_by_id(hash)
            .one(&db)
            .await
            .expect("query meta")
            .expect("meta row created");
        assert_eq!(saved.tags, vec![tag(1), tag(2)]);
    });
}

#[test]
fn updating_tags_preserves_existing_keywords_and_custom() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "owner", false).await;
        let grp = make_group(&db).await;
        let stor = make_storage(&db, owner.id, grp.id).await;
        let hash = uuid::Uuid::new_v4().as_bytes().to_vec();
        let ent = make_entry(&db, stor.id, owner.id, grp.id, Some(hash.clone())).await;

        meta::ActiveModel {
            hash: Set(hash.clone()),
            tags: Set(vec![tag(9)]),
            keywords: Set(vec!["sunset".to_string()]),
            custom: Set(serde_json::json!({"faces": 2})),
        }
        .insert(&db)
        .await
        .expect("seed meta");

        let owner_token = bearer_token(&db, owner).await;
        let app = byteburrow::web::routes().with_state(make_app_state(db.clone()));

        let req = Request::builder()
            .uri(format!(
                "/api/storage/{}/entries/tags?path={}",
                stor.id, ent.path
            ))
            .method("PUT")
            .header("Authorization", format!("Bearer {owner_token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({ "tags": [tag(3)] }).to_string(),
            ))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{}", body_string(res).await);

        let saved = meta::Entity::find_by_id(hash)
            .one(&db)
            .await
            .expect("query meta")
            .expect("meta row still exists");
        assert_eq!(saved.tags, vec![tag(3)]);
        assert_eq!(saved.keywords, vec!["sunset".to_string()]);
        assert_eq!(saved.custom, serde_json::json!({"faces": 2}));
    });
}

#[test]
fn updating_tags_on_an_unhashed_entry_is_rejected() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "owner", false).await;
        let grp = make_group(&db).await;
        let stor = make_storage(&db, owner.id, grp.id).await;
        let ent = make_entry(&db, stor.id, owner.id, grp.id, None).await;

        let owner_token = bearer_token(&db, owner).await;
        let app = byteburrow::web::routes().with_state(make_app_state(db.clone()));

        let req = Request::builder()
            .uri(format!(
                "/api/storage/{}/entries/tags?path={}",
                stor.id, ent.path
            ))
            .method("PUT")
            .header("Authorization", format!("Bearer {owner_token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({ "tags": [tag(1)] }).to_string(),
            ))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::CONFLICT,
            "{}",
            body_string(res).await
        );
    });
}

#[test]
fn non_owner_without_access_cannot_update_tags() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "owner", false).await;
        let stranger = make_user(&db, "stranger", false).await;
        let grp = make_group(&db).await;
        let stor = make_storage(&db, owner.id, grp.id).await;
        let hash = uuid::Uuid::new_v4().as_bytes().to_vec();
        let ent = make_entry(&db, stor.id, owner.id, grp.id, Some(hash)).await;

        let stranger_token = bearer_token(&db, stranger).await;
        let app = byteburrow::web::routes().with_state(make_app_state(db.clone()));

        let req = Request::builder()
            .uri(format!(
                "/api/storage/{}/entries/tags?path={}",
                stor.id, ent.path
            ))
            .method("PUT")
            .header("Authorization", format!("Bearer {stranger_token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({ "tags": [tag(1)] }).to_string(),
            ))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::FORBIDDEN,
            "{}",
            body_string(res).await
        );
    });
}

/// The shared entry is a directory; tags are set on a file within it (the
/// realistic case — `TagDialog.vue` edits tags on files, not share roots).
#[test]
fn writable_share_can_update_tags_but_read_only_share_cannot() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "owner", false).await;
        let recipient = make_user(&db, "recipient", false).await;
        let recipient_id = recipient.id;
        let grp = make_group(&db).await;
        let stor = make_storage(&db, owner.id, grp.id).await;

        let now = chrono::Utc::now();
        let dir_path = format!("st_dir_{}", uniq());
        std::fs::create_dir_all(std::path::Path::new(&stor.path).join(&dir_path))
            .expect("create shared directory");
        let dir = entry::ActiveModel {
            storage_id: Set(stor.id),
            user_id: Set(owner.id),
            group_id: Set(grp.id),
            parent_id: Set(None),
            path: Set(dir_path.clone()),
            hash: Set(None),
            entry_type: Set(EntryType::Directory),
            notify: Set(false),
            size: Set(0),
            modified_at: Set(now),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert directory");

        let hash = uuid::Uuid::new_v4().as_bytes().to_vec();
        entry::ActiveModel {
            storage_id: Set(stor.id),
            user_id: Set(owner.id),
            group_id: Set(grp.id),
            parent_id: Set(Some(dir.id)),
            path: Set(format!("{dir_path}/file.txt")),
            hash: Set(Some(hash.clone())),
            entry_type: Set(EntryType::File),
            notify: Set(false),
            size: Set(0),
            modified_at: Set(now),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert file");

        shared::ActiveModel {
            path_id: Set(dir.id),
            owner_id: Set(owner.id),
            token: Set(None),
            can_write: Set(false),
            user_ids: Set(vec![recipient_id]),
            group_ids: Set(vec![]),
            expires_at: Set(None),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert read-only share");

        let recipient_token = bearer_token(&db, recipient).await;
        let app = byteburrow::web::routes().with_state(make_app_state(db.clone()));

        let req = Request::builder()
            .uri(format!(
                "/api/storage/{}/entries/tags?path={dir_path}/file.txt",
                stor.id
            ))
            .method("PUT")
            .header("Authorization", format!("Bearer {recipient_token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({ "tags": [tag(1)] }).to_string(),
            ))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::FORBIDDEN,
            "{}",
            body_string(res).await
        );

        shared::ActiveModel {
            path_id: Set(dir.id),
            owner_id: Set(owner.id),
            token: Set(None),
            can_write: Set(true),
            user_ids: Set(vec![recipient_id]),
            group_ids: Set(vec![]),
            expires_at: Set(None),
            created_at: Set(now),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("insert writable share");

        let req = Request::builder()
            .uri(format!(
                "/api/storage/{}/entries/tags?path={dir_path}/file.txt",
                stor.id
            ))
            .method("PUT")
            .header("Authorization", format!("Bearer {recipient_token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({ "tags": [tag(4), tag(5)] }).to_string(),
            ))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{}", body_string(res).await);

        let saved = meta::Entity::find_by_id(hash)
            .one(&db)
            .await
            .expect("query meta")
            .expect("meta row created");
        assert_eq!(saved.tags, vec![tag(4), tag(5)]);
    });
}
