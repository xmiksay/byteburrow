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

use axum::http::{Request, StatusCode};
use byteburrow::auth::Auth;
use byteburrow::config::Config;
use byteburrow::entity::entry::EntryType;
use byteburrow::entity::{entry, meta, shared, user};
use byteburrow::web::AppState;
use minijinja::Environment;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tower::ServiceExt;

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// Unique suffix so parallel tests don't collide on unique columns.
fn uniq() -> u32 {
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

async fn make_user(db: &DatabaseConnection, tag: &str, admin: bool) -> user::Model {
    let name = format!("st_{tag}_{}", uniq());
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

fn make_app_state(db: DatabaseConnection) -> Arc<AppState> {
    Arc::new(AppState {
        db,
        config: (*Config::get()).clone(),
        jinja: Environment::new(),
        notify_reload: std::sync::Arc::new(tokio::sync::Notify::new()),
        workers: Default::default(),
    })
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
        let stor = common::storage_for(&db, owner.id, grp.id).await;
        let hash = uuid::Uuid::new_v4().as_bytes().to_vec();
        let ent = common::file_entry(&db, &stor, owner.id, grp.id, Some(hash.clone())).await;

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
            .body(common::tags_body(&[1, 2]))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::OK,
            "{}",
            common::body_string(res).await
        );

        let saved = meta::Entity::find_by_id(hash)
            .one(&db)
            .await
            .expect("query meta")
            .expect("meta row created");
        assert_eq!(saved.tags, vec![Uuid::from_u128(1), Uuid::from_u128(2)]);
    });
}

#[test]
fn updating_tags_preserves_existing_keywords_and_custom() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let owner = make_user(&db, "owner", false).await;
        let grp = make_group(&db).await;
        let stor = common::storage_for(&db, owner.id, grp.id).await;
        let hash = uuid::Uuid::new_v4().as_bytes().to_vec();
        let ent = common::file_entry(&db, &stor, owner.id, grp.id, Some(hash.clone())).await;

        meta::ActiveModel {
            hash: Set(hash.clone()),
            tags: Set(vec![Uuid::from_u128(9)]),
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
            .body(common::tags_body(&[3]))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::OK,
            "{}",
            common::body_string(res).await
        );

        let saved = meta::Entity::find_by_id(hash)
            .one(&db)
            .await
            .expect("query meta")
            .expect("meta row still exists");
        assert_eq!(saved.tags, vec![Uuid::from_u128(3)]);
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
        let stor = common::storage_for(&db, owner.id, grp.id).await;
        let ent = common::file_entry(&db, &stor, owner.id, grp.id, None).await;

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
            .body(common::tags_body(&[1]))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::CONFLICT,
            "{}",
            common::body_string(res).await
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
        let stor = common::storage_for(&db, owner.id, grp.id).await;
        let hash = uuid::Uuid::new_v4().as_bytes().to_vec();
        let ent = common::file_entry(&db, &stor, owner.id, grp.id, Some(hash)).await;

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
            .body(common::tags_body(&[1]))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::FORBIDDEN,
            "{}",
            common::body_string(res).await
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
        let stor = common::storage_for(&db, owner.id, grp.id).await;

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
            .body(common::tags_body(&[1]))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::FORBIDDEN,
            "{}",
            common::body_string(res).await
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
            .body(common::tags_body(&[4, 5]))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::OK,
            "{}",
            common::body_string(res).await
        );

        let saved = meta::Entity::find_by_id(hash)
            .one(&db)
            .await
            .expect("query meta")
            .expect("meta row created");
        assert_eq!(saved.tags, vec![Uuid::from_u128(4), Uuid::from_u128(5)]);
    });
}
