//! EXIF on the worker with a core fallback (ADR 0010, #118):
//! core's runner leaves `metadata` alone while a worker serving it was seen
//! within the grace window and runs it itself when none was.

use crate::common;

use std::time::Duration;

use byteburrow::config::Config;
use byteburrow::entity::{task, worker};
use byteburrow::job::{TaskRunner, queue};
use common::{runtime, test_db, uniq};
use sea_orm::{ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter};
use uuid::Uuid;

async fn status(db: &DatabaseConnection, hash: &[u8]) -> String {
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(queue::KIND_METADATA))
        .one(db)
        .await
        .expect("query task")
        .expect("task")
        .status
}

/// A `metadata` task for unreferenced content: running it is a no-op that
/// completes.
async fn enqueue(db: &DatabaseConnection) -> (Vec<u8>, Uuid) {
    let hash = format!("grace-{}", uniq()).into_bytes();
    queue::enqueue_content(db, &hash, "application/octet-stream")
        .await
        .expect("enqueue");
    let id = task::Entity::find()
        .filter(task::Column::Hash.eq(hash.clone()))
        .one(db)
        .await
        .expect("query")
        .expect("task")
        .id;
    (hash, id)
}

/// Run the runner (grace 120 s) on task `id` until it is done, or 5 s.
async fn run_until_done(db: &DatabaseConnection, hash: &[u8], id: Uuid) {
    let runner = TaskRunner::new(Config::get().database_url.clone(), 2, 1)
        .only(vec![id])
        .worker_grace(Duration::from_secs(120))
        .spawn()
        .await
        .expect("spawn");
    for _ in 0..100 {
        if status(db, hash).await == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    runner.stop().await;
    assert_eq!(status(db, hash).await, "done");
}

#[test]
fn core_runs_metadata_only_while_no_worker_serving_it_is_alive() {
    runtime().block_on(async {
        let db = test_db().await;
        let (hash, id) = enqueue(db).await;
        let (alive, _) = byteburrow::auth::worker::create(db, format!("grace-{}", uniq()), None)
            .await
            .expect("create worker");
        let runner = |grace| {
            TaskRunner::new(Config::get().database_url.clone(), 2, 1)
                .only(vec![id])
                .worker_grace(grace)
                .spawn()
        };

        // A worker seen just now, serving metadata: the runner leaves the
        // task to it.
        assert!(
            byteburrow::auth::worker::announce(db, alive.id, &[queue::KIND_METADATA], &[])
                .await
                .expect("announce")
        );
        let deferring = runner(Duration::from_secs(120)).await.expect("spawn");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        deferring.stop().await;
        assert_eq!(status(db, &hash).await, "pending");

        // Still live, but now running no metadata (like a future
        // thumbnails-only worker, #119): core runs the task itself. (Other
        // suites' workers connect to scratch DBs; the ones created here
        // never announce, so none serves metadata.)
        assert!(
            byteburrow::auth::worker::announce(db, alive.id, &[], &[])
                .await
                .expect("announce")
        );
        run_until_done(db, &hash, id).await;

        // Serving metadata again, but last seen 200 s ago — outside the
        // 120 s grace (a worker gone without a clean disconnect): core runs
        // the task.
        let (hash, id) = enqueue(db).await;
        assert!(
            byteburrow::auth::worker::announce(db, alive.id, &[queue::KIND_METADATA], &[])
                .await
                .expect("announce")
        );
        db.execute_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE worker SET last_seen_at = now() - interval '200 seconds' WHERE id = $1",
            [alive.id.into()],
        ))
        .await
        .expect("age the worker");
        run_until_done(db, &hash, id).await;

        worker::Entity::delete_by_id(alive.id)
            .exec(db)
            .await
            .expect("delete worker");
    });
}
