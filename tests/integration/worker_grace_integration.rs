//! EXIF on the worker with a core fallback (ADR 0010 amendment, #118):
//! core's runner leaves `metadata` alone while a worker serving it was seen
//! within the grace window and runs it itself when none was.

use crate::common;

use std::time::Duration;

use byteburrow::config::Config;
use byteburrow::entity::{task, worker};
use byteburrow::job::{TaskRunner, queue};
use common::{runtime, test_db, uniq};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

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

#[test]
fn core_runs_metadata_only_while_no_worker_serving_it_is_alive() {
    runtime().block_on(async {
        let db = test_db().await;
        // Unreferenced content: running the task is a no-op that completes.
        let hash = format!("grace-{}", uniq()).into_bytes();
        queue::enqueue_content(db, &hash).await.expect("enqueue");
        let id = task::Entity::find()
            .filter(task::Column::Hash.eq(hash.clone()))
            .one(db)
            .await
            .expect("query")
            .expect("task")
            .id;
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
            byteburrow::auth::worker::announce(db, alive.id, &[queue::KIND_METADATA])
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
            byteburrow::auth::worker::announce(db, alive.id, &[])
                .await
                .expect("announce")
        );

        let fallback = runner(Duration::from_secs(120)).await.expect("spawn");
        for _ in 0..100 {
            if status(db, &hash).await == "done" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        fallback.stop().await;
        assert_eq!(status(db, &hash).await, "done");

        worker::Entity::delete_by_id(alive.id)
            .exec(db)
            .await
            .expect("delete worker");
    });
}
