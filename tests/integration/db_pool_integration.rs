//! The process's DB pool is capped (ADR 0012, #92): with
//! `max_connections = 1` a second query waits for the connection held by a
//! transaction instead of opening another Postgres backend, and proceeds
//! once it is released.

use crate::common;

use std::time::Duration;

use byteburrow::config::Config;
use common::{runtime, test_database_url};
use sea_orm::{ConnectionTrait, TransactionTrait};

#[test]
fn pool_cap_queues_queries_instead_of_opening_connections() {
    runtime().block_on(async {
        test_database_url();
        common::ensure_config();
        let db = byteburrow::connect(&Config::get().database_url, 1)
            .await
            .expect("connect with a one-connection pool");

        let txn = db.begin().await.expect("hold the only connection");
        let blocked = tokio::time::timeout(
            Duration::from_millis(300),
            db.execute_unprepared("SELECT 1"),
        )
        .await;
        assert!(blocked.is_err(), "a second connection was opened");

        txn.commit().await.expect("release the connection");
        db.execute_unprepared("SELECT 1")
            .await
            .expect("the queued query runs once the connection is free");
        db.close().await.expect("close the pool");
    });
}
