//! Test-only support shared by DB-backed unit tests across modules.
//!
//! `cargo test --lib` runs every unit test in one process. Other modules
//! (e.g. `auth::tests`) initialize the process-wide `Config` singleton with an
//! unusable `database_url`, so DB tests must build their own local `Config`,
//! share a single `tokio::Runtime`, and migrate once.
//!
//! Pattern (see `src/job/classify.rs`):
//!   ```ignore
//!   test_support::runtime().block_on(async {
//!       let db = test_support::test_db().await;
//!       // ...
//!   });
//!   ```

use sea_orm::DatabaseConnection;
use sea_orm_migration::MigratorTrait;
use std::sync::OnceLock;
use tokio::sync::OnceCell;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static DB: OnceCell<DatabaseConnection> = OnceCell::const_new();

/// The shared process-lifetime test runtime. A per-test `#[tokio::test]`
/// runtime would be dropped mid-test and hang the connection pool's background
/// tasks.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("build shared test runtime"))
}

/// A shared, migrated test database connection. Connects with a locally-built
/// `Config` (not the process-wide singleton, which other modules may have
/// poisoned with a dead `database_url`).
pub async fn test_db() -> &'static DatabaseConnection {
    DB.get_or_init(|| async {
        let database_url = std::env::var("DATABASE_URL").expect(
                "DATABASE_URL is not set — run via `make test-unit`/`make test-integration`, which export it from TEST_DATABASE_URL (.env)",
            );
        let config = crate::config::Config::from_vars([
            ("BYTEBURROW__DATABASE_URL", database_url.as_str()),
            ("BYTEBURROW__SECRET_KEY", crate::config::TEST_SECRET_KEY),
        ])
        .expect("test config");

        let db = crate::db_connect(&config)
            .await
            .expect("connect to test database");
        crate::migration::Migrator::up(&db, None)
            .await
            .expect("run migrations");
        db
    })
    .await
}
