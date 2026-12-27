//! Nextcloud app passwords are encrypted at rest (ADR 0009): the storage
//! create/update API stores `v1:` ciphertext, never the plaintext, never
//! echoes it, and decrypts it again at the storage boundary when the stored
//! password is reused (update without a new password).
//!
//! Requires `DATABASE_URL` (see `auth_integration.rs`).

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine as _;
use byteburrow::auth::Auth;
use byteburrow::config::Config;
use byteburrow::entity::{group, storage, user};
use byteburrow::job::JobRunner;
use byteburrow::migration::Migrator;
use byteburrow::plugin::PluginRegistry;
use byteburrow::web::{AppState, storage as storage_web};
use minijinja::Environment;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
use sea_orm_migration::MigratorTrait;
use secrecy::ExposeSecret;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Once, OnceLock};
use tokio::sync::OnceCell;
use tower::ServiceExt;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static DB: OnceCell<DatabaseConnection> = OnceCell::const_new();

const APP_PASSWORD: &str = "app-pw-at-rest-7f3a";

fn uniq() -> u32 {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    nanos.wrapping_add(COUNTER.fetch_add(1, Ordering::Relaxed))
}

fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("build shared test runtime"))
}

async fn test_db() -> &'static DatabaseConnection {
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

fn make_app_state(db: DatabaseConnection) -> Arc<AppState> {
    let plugin_dir = std::env::temp_dir().join(format!("byteburrow_test_plugins_{}", uniq()));
    std::fs::create_dir_all(&plugin_dir).expect("create empty plugin dir");
    let registry = PluginRegistry::load_from_directory(&plugin_dir, &Default::default());
    let (job_runner, job_sender) = JobRunner::new(db.clone(), registry);
    // Never started; its runtime can't be dropped from async code.
    std::mem::forget(job_runner);

    Arc::new(AppState {
        db,
        config: (*Config::get()).clone(),
        jinja: Environment::new(),
        job_sender,
        notify_reload: Arc::new(tokio::sync::Notify::new()),
    })
}

/// A WebDAV stand-in that answers any request with 207 only when Basic auth
/// carries exactly `expected_auth`, else 401.
async fn spawn_mock_dav(expected_auth: String) -> String {
    let app = Router::new().fallback(any(move |req: Request<Body>| {
        let expected = expected_auth.clone();
        async move {
            let ok = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v == expected);
            let response: Response = if ok {
                (
                    StatusCode::MULTI_STATUS,
                    "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\"/>",
                )
                    .into_response()
            } else {
                StatusCode::UNAUTHORIZED.into_response()
            };
            response
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock dav");
    let addr = listener.local_addr().expect("mock dav addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve mock dav");
    });
    format!("http://{addr}")
}

async fn make_admin(db: &DatabaseConnection) -> (user::Model, group::Model) {
    let name = format!("sar_admin_{}", uniq());
    let u = user::ActiveModel {
        name: Set(name.clone()),
        description: Set(None),
        username: Set(name),
        password: Set(Auth::hash_password("pw").expect("hash password")),
        enabled: Set(true),
        admin: Set(true),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert admin");
    let g = group::ActiveModel {
        name: Set(format!("sar_group_{}", uniq())),
        description: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert group");
    (u, g)
}

fn json_request(method: &str, uri: &str, token: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn body_string(res: Response) -> String {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
fn nextcloud_app_password_is_encrypted_at_rest_and_reused_on_update() {
    runtime().block_on(async {
        let db = test_db().await.clone();
        let (admin, grp) = make_admin(&db).await;
        let token = Auth::new(admin.clone())
            .create_token(&db, None, None)
            .await
            .expect("create token");

        let username = format!("owner{}", uniq());
        let expected_auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{APP_PASSWORD}"))
        );
        let base_url = spawn_mock_dav(expected_auth).await;
        let app = storage_web::router().with_state(make_app_state(db.clone()));

        // Wrong app password: the probe fails, nothing is stored.
        let req = json_request(
            "POST",
            "/",
            &token,
            serde_json::json!({
                "name": format!("sar_bad_{}", uniq()),
                "path": "ignored",
                "default_user": admin.id,
                "default_group": grp.id,
                "backend": "nextcloud",
                "remote_url": base_url,
                "remote_username": username,
                "remote_password": "wrong-password",
            }),
        );
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);

        // Correct app password: created, response never echoes it.
        let req = json_request(
            "POST",
            "/",
            &token,
            serde_json::json!({
                "name": format!("sar_ok_{}", uniq()),
                "path": "ignored",
                "default_user": admin.id,
                "default_group": grp.id,
                "backend": "nextcloud",
                "remote_url": base_url,
                "remote_username": username,
                "remote_password": APP_PASSWORD,
            }),
        );
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_string(res).await;
        assert!(
            !body.contains(APP_PASSWORD),
            "response leaks password: {body}"
        );
        let id = serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"]
            .as_i64()
            .expect("storage id") as i32;

        let row = storage::Entity::find_by_id(id)
            .one(&db)
            .await
            .unwrap()
            .expect("storage row");
        let stored = row.remote_password.clone().expect("password stored");
        assert!(stored.starts_with("v1:"), "not the v1 format: {stored}");
        assert!(!stored.contains(APP_PASSWORD), "stored in plaintext");
        let keys = &Config::get().secret_key;
        let decrypted = row
            .decrypt_remote_password(keys)
            .expect("decrypts")
            .expect("present");
        assert_eq!(decrypted.expose_secret(), APP_PASSWORD);

        // Update without a password: the stored one is decrypted for the
        // probe (mock accepts only the exact credentials) and kept.
        let req = json_request(
            "PUT",
            &format!("/{id}"),
            &token,
            serde_json::json!({ "description": "renamed" }),
        );
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{}", body_string(res).await);

        let row = storage::Entity::find_by_id(id)
            .one(&db)
            .await
            .unwrap()
            .expect("storage row");
        let decrypted = row
            .decrypt_remote_password(keys)
            .expect("decrypts")
            .expect("still present");
        assert_eq!(decrypted.expose_secret(), APP_PASSWORD);

        // Empty string clears it (ADR 0008 sentinel) — the probe then fails.
        let req = json_request(
            "PUT",
            &format!("/{id}"),
            &token,
            serde_json::json!({ "remote_password": "" }),
        );
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    });
}
