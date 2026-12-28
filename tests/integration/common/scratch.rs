//! A scratch database of its own for suites that must not share the suite
//! DB: migration up/down runs, and the worker round trips (a connected
//! worker claims every due task of its kinds, which would race the other
//! suites' tasks).

use sea_orm::sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sea_orm::{ConnectionTrait, DatabaseConnection, SqlxPostgresConnector};
use std::str::FromStr;

use super::{test_database_url, uniq};

/// A fresh scratch database (name ends in `_test`, like the guard requires).
/// The returned guard drops it again, also when an assertion panics.
pub async fn scratch_db(admin: &DatabaseConnection) -> (ScratchDb, DatabaseConnection) {
    scratch_db_with(admin, 1).await
}

/// [`scratch_db`] with a pool of `max_connections`.
pub async fn scratch_db_with(
    admin: &DatabaseConnection,
    max_connections: u32,
) -> (ScratchDb, DatabaseConnection) {
    let name = format!("bb_scratch_{}_test", uniq());
    admin
        .execute_unprepared(&format!("CREATE DATABASE \"{name}\""))
        .await
        .expect("create scratch database");
    let guard = ScratchDb(name.clone());
    let opts = PgConnectOptions::from_str(&test_database_url())
        .expect("test url")
        .database(&name);
    let pool = PgPoolOptions::new()
        .max_connections(max_connections)
        .connect_with(opts)
        .await
        .expect("connect scratch database");
    (guard, SqlxPostgresConnector::from_sqlx_postgres_pool(pool))
}

/// Drops the scratch database on scope exit. `Drop` runs inside the test's
/// `block_on` (or while unwinding from it), so it uses its own thread and
/// runtime; `WITH (FORCE)` ends the scratch connection still open on a panic.
pub struct ScratchDb(String);

impl Drop for ScratchDb {
    fn drop(&mut self) {
        let sql = format!("DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)", self.0);
        let dropped = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build drop runtime");
            rt.block_on(async {
                let pool = PgPoolOptions::new()
                    .max_connections(1)
                    .connect(&test_database_url())
                    .await
                    .map_err(|e| e.to_string())?;
                SqlxPostgresConnector::from_sqlx_postgres_pool(pool)
                    .execute_unprepared(&sql)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
        })
        .join();
        if !matches!(dropped, Ok(Ok(()))) {
            eprintln!("could not drop scratch database {}: {dropped:?}", self.0);
        }
    }
}
