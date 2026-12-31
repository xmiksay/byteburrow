//! Test-only support shared by DB-backed unit tests across modules.
//!
//! `cargo test --lib` runs every unit test in one process. Other modules
//! (e.g. `auth::tests`) initialize the process-wide `Config` singleton with an
//! unusable `database_url`, so DB tests must build their own local `Config`,
//! share a single `tokio::Runtime`, and migrate once.
//!
//! Pattern (see `src/job/metadata.rs`):
//!   ```ignore
//!   test_support::runtime().block_on(async {
//!       let db = test_support::test_db().await;
//!       // ...
//!   });
//!   ```

pub use crate::test_scratch::scratch_dir;
use sea_orm::DatabaseConnection;
use sea_orm_migration::MigratorTrait;
use std::sync::OnceLock;
use tokio::sync::OnceCell;

/// Many tests share one pool concurrently; the production default (4)
/// would only queue them.
const TEST_MAX_CONNECTIONS: u32 = 10;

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
        let database_url = crate::test_db_guard::test_database_url();
        let config = crate::config::Config::from_vars([
            ("BYTEBURROW__DATABASE_URL", database_url.as_str()),
            ("BYTEBURROW__SECRET_KEY", crate::config::TEST_SECRET_KEY),
        ])
        .expect("test config");

        let db = crate::connect(&config.database_url, TEST_MAX_CONNECTIONS)
            .await
            .expect("connect to test database");
        // The guarded `*_test` DB is disposable: recreate a pre-baseline
        // (#93) schema instead of failing on it.
        match crate::migration::ensure_not_pre_baseline(&db).await {
            Ok(()) => crate::migration::Migrator::up(&db, None)
                .await
                .expect("run migrations"),
            Err(sea_orm::DbErr::Migration(_)) => {
                eprintln!("test database has a pre-baseline schema; recreating it (migrate fresh)");
                crate::migration::Migrator::fresh(&db)
                    .await
                    .expect("recreate test database");
            }
            Err(e) => panic!("check migration history: {e}"),
        }
        db
    })
    .await
}

#[cfg(test)]
mod tests {
    use crate::test_db_guard::effective_database_name;

    #[test]
    fn effective_name_comes_from_path() {
        assert_eq!(
            effective_database_name("postgres:///byteburrow_test?host=/run/postgresql").as_deref(),
            Some("byteburrow_test")
        );
    }

    #[test]
    fn dbname_query_parameter_overrides_path() {
        // The guard must see the database sqlx really connects to.
        assert_eq!(
            effective_database_name(
                "postgres:///byteburrow_test?host=/run/postgresql&dbname=byteburrow"
            )
            .as_deref(),
            Some("byteburrow")
        );
    }

    #[test]
    fn percent_encoded_name_is_decoded() {
        assert_eq!(
            effective_database_name("postgres://localhost/byteburrow%5Ftest").as_deref(),
            Some("byteburrow_test")
        );
    }
}
