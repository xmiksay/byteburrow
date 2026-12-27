//! Shared harness for the security regression suites
//! (`path_safety_integration.rs`, `basic_auth_hardening_integration.rs`,
//! `request_id_integration.rs`): one process-lifetime runtime + migrated DB,
//! user/group/storage fixtures and request helpers.
#![allow(dead_code)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use base64::Engine;
use byteburrow::auth::Auth;
use byteburrow::config::Config;
use byteburrow::entity::entry::EntryType;
use byteburrow::entity::{entry, group, shared, storage, user};
use byteburrow::migration::Migrator;
use byteburrow::web::AppState;
use chrono::Utc;
use sea_orm::{ActiveModelTrait, DatabaseConnection, Set};
use sea_orm_migration::MigratorTrait;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Once, OnceLock};
use tokio::sync::OnceCell;
use tower::ServiceExt;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static DB: OnceCell<DatabaseConnection> = OnceCell::const_new();
static COUNTER: AtomicU32 = AtomicU32::new(0);

pub fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("build shared test runtime"))
}

pub async fn test_db() -> &'static DatabaseConnection {
    DB.get_or_init(|| async {
        static CONFIG_INIT: Once = Once::new();
        CONFIG_INIT.call_once(|| {
            let database_url = std::env::var("DATABASE_URL").expect(
                "DATABASE_URL is not set — run via `make test-unit`/`make test-integration`, which export it from TEST_DATABASE_URL (.env)",
            );
            let config = Config::from_vars([
                ("BYTEBURROW__DATABASE_URL", database_url.as_str()),
                (
                    "BYTEBURROW__SECRET_KEY",
                    byteburrow::config::TEST_SECRET_KEY,
                ),
            ])
            .expect("test config");
            Config::set(Arc::new(config));
        });
        let db = byteburrow::db_connect(&Config::get())
            .await
            .expect("connect to test database");
        Migrator::up(&db, None).await.expect("run migrations");
        db
    })
    .await
}

/// Globally unique suffix: the scratch DB accumulates rows across runs and
/// usernames are not unique in the schema.
pub fn uniq() -> String {
    format!(
        "{}_{}_{}",
        std::process::id(),
        Utc::now().timestamp_micros(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

pub async fn make_user(db: &DatabaseConnection, tag: &str, password: &str) -> user::Model {
    let name = format!("sec_{tag}_{}", uniq());
    user::ActiveModel {
        name: Set(name.clone()),
        description: Set(None),
        username: Set(name),
        password: Set(Auth::hash_password(password).expect("hash password")),
        enabled: Set(true),
        admin: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert user")
}

pub async fn make_group(db: &DatabaseConnection) -> group::Model {
    group::ActiveModel {
        name: Set(format!("sec_group_{}", uniq())),
        description: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert group")
}

/// A local storage rooted in a fresh temp dir, owned by `owner`.
pub async fn make_storage(
    db: &DatabaseConnection,
    owner: &user::Model,
) -> (storage::Model, std::path::PathBuf) {
    let grp = make_group(db).await;
    let root = std::env::temp_dir().join(format!("byteburrow_sec_{}", uniq()));
    std::fs::create_dir_all(&root).expect("create storage root");
    let stor = storage::ActiveModel {
        name: Set(format!("sec_storage_{}", uniq())),
        description: Set(None),
        path: Set(root.to_string_lossy().into_owned()),
        default_user: Set(owner.id),
        default_group: Set(grp.id),
        ignore_patterns: Set(String::new()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert storage");
    (stor, root)
}

/// Create a directory entry at `path` and share it with `recipient`.
/// Returns the share id.
pub async fn share_dir(
    db: &DatabaseConnection,
    stor: &storage::Model,
    path: &str,
    recipient: &user::Model,
    can_write: bool,
) -> i32 {
    let now = Utc::now().naive_utc();
    let e = entry::ActiveModel {
        storage_id: Set(stor.id),
        user_id: Set(stor.default_user),
        group_id: Set(stor.default_group),
        parent_id: Set(None),
        path: Set(path.to_string()),
        entry_type: Set(EntryType::Directory),
        notify: Set(false),
        skip_plugins: Set(false),
        size: Set(0),
        modified_at: Set(now),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert entry");
    shared::ActiveModel {
        path_id: Set(e.id),
        owner_id: Set(stor.default_user),
        token: Set(None),
        can_write: Set(can_write),
        user_ids: Set(vec![recipient.id]),
        group_ids: Set(vec![]),
        expires_at: Set(None),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert share")
    .id
}

/// `AppState` with a dangling job channel — none of these routes enqueue
/// work that a test waits on.
pub fn make_state(db: DatabaseConnection) -> Arc<AppState> {
    let (job_sender, _rx) = tokio::sync::mpsc::channel(16);
    Arc::new(AppState {
        db,
        config: Config::get().as_ref().clone(),
        jinja: minijinja::Environment::new(),
        job_sender,
        notify_reload: Arc::new(tokio::sync::Notify::new()),
    })
}

pub async fn bearer(db: &DatabaseConnection, user: &user::Model) -> String {
    let token = Auth::new(user.clone())
        .create_token(db, None, None)
        .await
        .expect("create token");
    format!("Bearer {token}")
}

pub fn basic(user: &str, pass: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
    format!("Basic {encoded}")
}

/// Send `req` through `app`; return status, headers and the body as text.
pub async fn send(app: Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, String) {
    let res = app.oneshot(req).await.expect("infallible router");
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("read body");
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}
