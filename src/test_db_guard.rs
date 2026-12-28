//! Test-database guard shared by the lib's DB-backed unit tests
//! (`test_support`) and every integration suite (`tests/integration/common`,
//! which includes this file via `#[path]` since `cfg(test)` items are
//! invisible to integration-test crates).
//!
//! The schema-resetting test setup must never run against a dev/prod
//! database, even when `cargo test` is run directly with some `DATABASE_URL`
//! exported. The database name is resolved with sqlx's own URL parser, so a
//! `?dbname=` query parameter (which overrides the path) or percent-encoding
//! cannot slip past the check.

use sea_orm::sqlx::postgres::PgConnectOptions;
use std::str::FromStr;

/// The database a Postgres URL actually connects to, as sqlx resolves it.
pub fn effective_database_name(url: &str) -> Option<String> {
    PgConnectOptions::from_str(url)
        .ok()?
        .get_database()
        .map(str::to_owned)
}

/// `DATABASE_URL` for tests. Panics (test setup only) when it is missing or
/// does not point at a database whose name ends in `_test`.
pub fn test_database_url() -> String {
    let url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
        panic!(
            "DATABASE_URL is not set — run via `make test-unit`/`make test-integration`, \
             which export it from TEST_DATABASE_URL (.env)"
        )
    });
    match effective_database_name(&url) {
        Some(name) if name.len() > "_test".len() && name.ends_with("_test") => url,
        other => panic!(
            "refusing to run tests against database {other:?} — set TEST_DATABASE_URL to a \
             database whose name ends in `_test`"
        ),
    }
}
