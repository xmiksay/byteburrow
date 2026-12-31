//! Lock-wait assertions without sleeps (#133): a test holds a lock in its
//! own transaction, starts the call that must wait, and polls
//! `pg_blocking_pids` until a session waits on the holder — proof the
//! call reached the lock and blocks, never a timing guess.

use byteburrow::config::Config;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use std::time::{Duration, Instant};

/// The backend pid of `conn` (a transaction's connection).
pub async fn backend_pid<C: ConnectionTrait>(conn: &C) -> i32 {
    conn.query_one_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT pg_backend_pid() AS pid",
    ))
    .await
    .expect("pg_backend_pid")
    .expect("a row")
    .try_get("", "pid")
    .expect("pid")
}

/// Wait until some session is blocked by backend `holder`; returns that
/// session's pid. Panics after 30 s (the call never reached the lock).
pub async fn wait_blocked_by(db: &DatabaseConnection, holder: i32) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let blocked = db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT pid FROM pg_stat_activity \
                 WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
                [holder.into()],
            ))
            .await
            .expect("pg_blocking_pids");
        if let Some(row) = blocked {
            return row.try_get("", "pid").expect("pid");
        }
        assert!(
            Instant::now() < deadline,
            "nothing waits on backend {holder}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A pool of its own for a lock-wait test, on the migrated test database.
/// On the shared pool a test's lock holder can wait for a call that waits
/// for a connection other suites' holders keep — nothing ever blocks on
/// the holder then, and `wait_blocked_by` times out.
pub async fn own_pool() -> DatabaseConnection {
    super::test_db().await;
    byteburrow::connect(&Config::get().database_url, 6)
        .await
        .expect("connect to the test database")
}

/// Wait until a session other than `except` is blocked by any of
/// `holders`; returns its pid. For a second waiter queued behind a first
/// one: Postgres may report it blocked by the holder or by the first
/// waiter. Panics after 30 s.
pub async fn wait_blocked_by_any(db: &DatabaseConnection, holders: &[i32], except: i32) -> i32 {
    let list = holders
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let blocked = db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                format!(
                    "SELECT pid FROM pg_stat_activity \
                     WHERE pid <> $1 AND pg_blocking_pids(pid) && ARRAY[{list}]::int[] LIMIT 1"
                ),
                [except.into()],
            ))
            .await
            .expect("pg_blocking_pids");
        if let Some(row) = blocked {
            return row.try_get("", "pid").expect("pid");
        }
        assert!(
            Instant::now() < deadline,
            "nothing else waits on backends {list}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
