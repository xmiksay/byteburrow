//! Shared harness of the integration binary: one process-lifetime runtime,
//! one global `Config`, one migrated test DB, user/group/storage fixtures
//! and request helpers. Every suite shares this process, so global state
//! (`Config`, rate limiters, credential cache) is set up here once and
//! fixtures use unique names ([`uniq`]).
#![allow(dead_code)]
use uuid::Uuid;

#[path = "../../../src/test_db_guard.rs"]
mod test_db_guard;
pub use test_db_guard::test_database_url;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use byteburrow::auth::Auth;
use byteburrow::config::Config;
use byteburrow::entity::entry::EntryType;
use byteburrow::entity::{entry, group, shared, storage, task, user};
use byteburrow::migration::Migrator;
use byteburrow::web::AppState;
use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use sea_orm_migration::MigratorTrait;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Once, OnceLock};
use tokio::sync::OnceCell;
use tower::ServiceExt;

pub mod content;
pub mod dlna;
pub mod face;
pub mod ftp;
pub mod image;
pub mod locks;
pub mod nextcloud;
pub mod s3;
pub mod scratch;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static DB: OnceCell<DatabaseConnection> = OnceCell::const_new();
static COUNTER: AtomicU32 = AtomicU32::new(0);

pub fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("build shared test runtime"))
}

/// Set the process-wide `Config` (test DB URL, test secret key, defaults
/// otherwise). `Config::set` panics on a second call, so every suite goes
/// through this one guard.
pub fn ensure_config() {
    // Pure middleware suites (rate limit, security headers) need a config
    // but no database, so they also run without DATABASE_URL on a stub URL
    // nothing connects to; `test_db` itself requires the guarded URL. The
    // guard runs outside `call_once`: a panic inside would poison the `Once`
    // and every later test would fail with "poisoned" instead of the guard's
    // message.
    let database_url = match std::env::var_os("DATABASE_URL") {
        Some(_) => test_database_url(),
        None => "postgres://unused".to_string(),
    };
    static CONFIG_INIT: Once = Once::new();
    CONFIG_INIT.call_once(|| {
        let thumbnails = thumbnail_dir();
        let config = Config::from_vars([
            ("BYTEBURROW__DATABASE_URL", database_url.as_str()),
            (
                "BYTEBURROW__SECRET_KEY",
                byteburrow::config::TEST_SECRET_KEY,
            ),
            ("BYTEBURROW__THUMBNAIL_STORAGE", thumbnails.as_str()),
        ])
        .expect("test config");
        Config::set(Arc::new(config));
    });
}

/// Where the suites' thumbnails go: next to the test binary (never `/tmp`),
/// keyed by content hash like everything else, so suites share it safely.
pub fn thumbnail_dir() -> String {
    std::env::current_exe()
        .expect("test binary path")
        .with_file_name("integration-thumbnails")
        .to_string_lossy()
        .into_owned()
}

pub async fn test_db() -> &'static DatabaseConnection {
    // Checked per call (not only in the init below) so every DB test reports
    // a missing/unguarded DATABASE_URL itself.
    test_database_url();
    ensure_config();
    DB.get_or_init(|| async {
        // Suites run in parallel on one pool; the production default (4)
        // would only queue them.
        let db = byteburrow::connect(&Config::get().database_url, 10)
            .await
            .expect("connect to test database");
        // The guarded `*_test` DB is disposable: recreate a pre-baseline
        // (#93) schema instead of failing on it.
        match byteburrow::migration::ensure_not_pre_baseline(&db).await {
            Ok(()) => Migrator::up(&db, None).await.expect("run migrations"),
            Err(sea_orm::DbErr::Migration(_)) => {
                eprintln!("test database has a pre-baseline schema; recreating it (migrate fresh)");
                Migrator::fresh(&db).await.expect("recreate test database");
            }
            Err(e) => panic!("check migration history: {e}"),
        }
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
        password: Set(Auth::hash_password_sync(password).expect("hash password")),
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

/// A storage owned by `owner` with `default_group`, rooted in a fresh temp
/// dir (share access resolves paths inside the root, so it must exist).
pub async fn storage_for(
    db: &DatabaseConnection,
    owner: Uuid,
    default_group: Uuid,
) -> storage::Model {
    let root = std::env::temp_dir().join(format!("byteburrow_it_{}", uniq()));
    std::fs::create_dir_all(&root).expect("create storage root");
    storage::ActiveModel {
        name: Set(format!("it_storage_{}", uniq())),
        description: Set(None),
        path: Set(root.to_string_lossy().into_owned()),
        default_user: Set(owner),
        default_group: Set(default_group),
        ignore_patterns: Set(String::new()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert storage")
}

/// A file entry row at a unique path (no file on disk), optionally hashed.
pub async fn file_entry(
    db: &DatabaseConnection,
    stor: &storage::Model,
    owner: Uuid,
    group: Uuid,
    hash: Option<Vec<u8>>,
) -> entry::Model {
    let now = Utc::now();
    entry::ActiveModel {
        storage_id: Set(stor.id),
        user_id: Set(owner),
        group_id: Set(group),
        parent_id: Set(None),
        path: Set(format!("it_entry_{}", uniq())),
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

/// Create a directory entry at `path` and share it with `recipient`.
/// Returns the share id.
pub async fn share_dir(
    db: &DatabaseConnection,
    stor: &storage::Model,
    path: &str,
    recipient: &user::Model,
    can_write: bool,
) -> Uuid {
    let now = Utc::now();
    let e = dir_entry(db, stor, path).await;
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

/// The entry row at `path` (a directory), created if missing.
pub async fn dir_entry(db: &DatabaseConnection, stor: &storage::Model, path: &str) -> entry::Model {
    if let Some(e) = entry::Entity::find()
        .filter(entry::Column::StorageId.eq(stor.id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("find entry")
    {
        return e;
    }
    let now = Utc::now();
    entry::ActiveModel {
        storage_id: Set(stor.id),
        user_id: Set(stor.default_user),
        group_id: Set(stor.default_group),
        parent_id: Set(None),
        path: Set(path.to_string()),
        entry_type: Set(EntryType::Directory),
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

/// A public link on the directory `path`; returns the plaintext token.
pub async fn public_share(
    db: &DatabaseConnection,
    stor: &storage::Model,
    path: &str,
    can_write: bool,
) -> String {
    let e = dir_entry(db, stor, path).await;
    let token = format!("tok{}", uniq()).replace('_', "");
    shared::ActiveModel {
        path_id: Set(e.id),
        owner_id: Set(stor.default_user),
        token: Set(Some(token.clone())),
        can_write: Set(can_write),
        user_ids: Set(vec![]),
        group_ids: Set(vec![]),
        expires_at: Set(None),
        created_at: Set(Utc::now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert public share");
    token
}

/// A Basic header with a fresh app password of `user` (ADR 0014).
pub async fn app_password_basic(db: &DatabaseConnection, user: &user::Model) -> String {
    use secrecy::ExposeSecret;
    let (_, token) = byteburrow::auth::app_password::create(db, user.id, "test".into())
        .await
        .expect("create app password");
    basic(&user.username, token.expose_secret())
}

/// A `session_token` cookie header value for `user` (the web session).
pub async fn session_cookie(db: &DatabaseConnection, user: &user::Model) -> String {
    let token = Auth::new(user.clone())
        .create_token(db, None, None)
        .await
        .expect("create token");
    format!("session_token={token}")
}

/// Every route of the server (incl. `/api` nesting, `/s/`, DAV).
pub fn full_app(db: &DatabaseConnection) -> Router {
    byteburrow::web::routes().with_state(make_state(db.clone()))
}

/// `AppState` with a dangling job channel — none of these routes enqueue
/// work that a test waits on.
pub fn make_state(db: DatabaseConnection) -> Arc<AppState> {
    Arc::new(AppState {
        db,
        config: Config::get().as_ref().clone(),
        jinja: byteburrow::web::build_jinja().expect("compile templates"),
        notify_reload: Arc::new(tokio::sync::Notify::new()),
        workers: Default::default(),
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

/// Run the task `(hash, kind, params_key)` until it reached a final state
/// (`done` / `failed`) and return it. Only that task is claimed: the queue is
/// shared by every test in this binary, and claiming another test's task
/// would race its assertions on attempts/status.
pub async fn run_task(
    db: &DatabaseConnection,
    hash: &[u8],
    kind: &str,
    params_key: &str,
) -> task::Model {
    for _ in 0..200 {
        let found = task::Entity::find()
            .filter(task::Column::Hash.eq(hash.to_vec()))
            .filter(task::Column::Kind.eq(kind))
            .filter(task::Column::ParamsKey.eq(params_key))
            .one(db)
            .await
            .expect("query task");
        if let Some(t) = found {
            if t.status == "done" || t.status == "failed" {
                return t;
            }
            let ran = byteburrow::job::run_tasks_until_settled(db, &[t.id])
                .await
                .expect("run task queue");
            if ran > 0 {
                continue;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("task ({kind}, {params_key}) never finished");
}

/// A JSON id field (a UUID string, #93) as a `Uuid`; `None` when absent or
/// not a UUID.
pub fn json_uuid(v: &serde_json::Value) -> Option<uuid::Uuid> {
    v.as_str()?.parse().ok()
}

/// A response body as text.
pub async fn body_string(res: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A JSON `{"tags": [...]}` request body of tag ids `ns` (as `Uuid::from_u128`;
/// `meta.tags` holds ids without an FK, so no tag rows are needed).
pub fn tags_body(ns: &[u128]) -> Body {
    let tags: Vec<Uuid> = ns.iter().map(|&n| Uuid::from_u128(n)).collect();
    Body::from(serde_json::json!({ "tags": tags }).to_string())
}
