//! The durable task queue (ADR 0010 decision 2, ADR 0011 "To validate"): a
//! failed task is retried after a backoff, an expired lease returns the task
//! to the queue exactly once, the attempts cap leaves a task `failed`, and an
//! unchanged re-scan neither reads the file nor queues work.

use crate::common;

use std::os::unix::fs::PermissionsExt;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use byteburrow::entity::task;
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use common::{bearer, make_state, make_storage, make_user, runtime, send, test_db, uniq};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, Statement,
};

async fn find_task(db: &DatabaseConnection, kind: &str, key: &str) -> Option<task::Model> {
    task::Entity::find()
        .filter(task::Column::Kind.eq(kind))
        .filter(task::Column::ParamsKey.eq(key))
        .one(db)
        .await
        .expect("query task")
}

fn chmod(path: &std::path::Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

/// A `hash` task that fails transiently (file unreadable) is scheduled for a
/// retry with backoff; once due again and the cause is gone, it completes.
#[test]
fn failed_task_is_retried_after_backoff() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "retry", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());
        std::fs::write(root.join("locked.bin"), b"secret bytes").unwrap();
        chmod(&root.join("locked.bin"), 0o000);
        // Running as root (container CI) reads it anyway and the task would
        // never fail.
        assert!(
            std::fs::read(root.join("locked.bin")).is_err(),
            "precondition: reading the file fails"
        );

        let row = storage.ensure_entry(db, "locked.bin").await.expect("track");
        let key = row.id.to_string();
        // Run only this test's task until it failed once.
        let id = find_task(db, queue::KIND_HASH, &key)
            .await
            .expect("task")
            .id;
        let mut failed = None;
        for _ in 0..200 {
            byteburrow::job::run_tasks_until_settled(db, &[id])
                .await
                .unwrap();
            let t = find_task(db, queue::KIND_HASH, &key).await.expect("task");
            assert_ne!(t.status, "done", "the unreadable file was hashed: {t:?}");
            if t.attempts >= 1 && t.status == "pending" {
                failed = Some(t);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let failed = failed.expect("the re-hash task never failed");
        assert!(failed.last_error.is_some(), "error recorded: {failed:?}");
        assert!(
            failed.next_attempt_at > chrono::Utc::now() + chrono::Duration::seconds(20),
            "retry scheduled with backoff: {failed:?}"
        );

        // The cause goes away and the backoff elapses.
        chmod(&root.join("locked.bin"), 0o644);
        db.execute_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE task SET next_attempt_at = now() WHERE id = $1",
            [failed.id.into()],
        ))
        .await
        .unwrap();
        let done = common::run_task(db, &[], queue::KIND_HASH, &key).await;
        assert_eq!(done.status, "done", "{done:?}");
        assert_eq!(done.attempts, 2);
        let hashed = storage.ensure_entry(db, "locked.bin").await.unwrap();
        assert!(hashed.hash.is_some());
        std::fs::remove_dir_all(root).ok();
    });
}

/// An expired lease puts the task back exactly once; the stale holder can
/// no longer complete it; the attempts cap leaves it `failed`.
#[test]
fn expired_lease_is_reclaimed_once_and_attempts_are_capped() {
    runtime().block_on(async {
        let db = test_db().await;
        // A kind no runner executes, so only this test claims it.
        let kind = format!("test-lease-{}", uniq());
        let kinds = [kind.as_str()];
        queue::enqueue(
            db,
            b"lease",
            &kind,
            serde_json::json!({}),
            "",
            queue::OnExisting::Keep,
        )
        .await
        .unwrap();

        let first = queue::claim(db, &kinds, None, 10).await.unwrap();
        assert_eq!(first.len(), 1);
        assert!(
            queue::claim(db, &kinds, None, 10).await.unwrap().is_empty(),
            "leased"
        );

        let expire = |id: uuid::Uuid| async move {
            db.execute_raw(Statement::from_sql_and_values(
                sea_orm::DbBackend::Postgres,
                "UPDATE task SET lease_until = now() - interval '1 second' WHERE id = $1",
                [id.into()],
            ))
            .await
            .unwrap();
        };
        expire(first[0].id).await;
        let second = queue::claim(db, &kinds, None, 10).await.unwrap();
        assert_eq!(second.len(), 1, "expired lease returns to the queue");
        assert_eq!(second[0].attempts, 2);
        assert!(
            queue::claim(db, &kinds, None, 10).await.unwrap().is_empty(),
            "exactly once"
        );

        // The first holder lost its lease: its completion is ignored.
        queue::complete(db, &first[0]).await.unwrap();
        let t = find_task(db, &kind, "").await.unwrap();
        assert_eq!(t.status, "leased");

        // Retryable failures until the cap → failed for good.
        let mut current = second[0].clone();
        loop {
            queue::fail(db, &current, "boom", true).await.unwrap();
            let t = find_task(db, &kind, "").await.unwrap();
            if t.status == "failed" {
                assert_eq!(t.attempts, queue::MAX_ATTEMPTS);
                break;
            }
            assert_eq!(t.status, "pending");
            db.execute_raw(Statement::from_sql_and_values(
                sea_orm::DbBackend::Postgres,
                "UPDATE task SET next_attempt_at = now() WHERE id = $1",
                [t.id.into()],
            ))
            .await
            .unwrap();
            current = queue::claim(db, &kinds, None, 1).await.unwrap().remove(0);
        }
        assert!(queue::claim(db, &kinds, None, 10).await.unwrap().is_empty());

        // A non-retryable failure is final at once.
        let kind2 = format!("test-final-{}", uniq());
        queue::enqueue(
            db,
            b"x",
            &kind2,
            serde_json::json!({}),
            "",
            queue::OnExisting::Keep,
        )
        .await
        .unwrap();
        let t = queue::claim(db, &[kind2.as_str()], None, 1)
            .await
            .unwrap()
            .remove(0);
        queue::fail(db, &t, "bad input", false).await.unwrap();
        assert_eq!(find_task(db, &kind2, "").await.unwrap().status, "failed");
    });
}

/// An id filter claims only the listed tasks — the scoping
/// `run_tasks_until_settled` relies on — with the runner's own SQL.
#[test]
fn claim_with_ids_takes_only_those_tasks() {
    runtime().block_on(async {
        let db = test_db().await;
        let kind = format!("test-ids-{}", uniq());
        for key in ["a", "b"] {
            let params = serde_json::json!({});
            queue::enqueue(db, b"ids", &kind, params, key, queue::OnExisting::Keep)
                .await
                .unwrap();
        }
        let b = find_task(db, &kind, "b").await.unwrap();
        let kinds = [kind.as_str()];
        let only_b = queue::claim(db, &kinds, Some(&[b.id]), 10).await.unwrap();
        assert_eq!(only_b.iter().map(|t| t.id).collect::<Vec<_>>(), [b.id]);
        let rest = queue::claim(db, &kinds, None, 10).await.unwrap();
        assert_eq!(
            rest.iter()
                .map(|t| t.params_key.as_str())
                .collect::<Vec<_>>(),
            ["a"]
        );
    });
}

/// Once processed, an unchanged file is never read again by a re-scan: the
/// file is made unreadable and the scan still reports nothing to do.
#[test]
fn unchanged_rescan_does_not_read_the_file() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "rescan", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor.clone());
        let content = format!("scan me {}", uniq());
        let row = storage
            .put_bytes(db, "keep/file.txt", content.as_bytes())
            .await
            .unwrap();
        let hash = row.hash.clone().unwrap();
        let processed = common::run_task(db, &hash, queue::KIND_METADATA, "").await;
        assert_eq!(processed.status, "done");

        chmod(&root.join("keep/file.txt"), 0o000);
        assert!(
            std::fs::read(root.join("keep/file.txt")).is_err(),
            "precondition: reading the file fails"
        );

        let app = byteburrow::web::routes().with_state(make_state(db.clone()));
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/storage/{}/scan", stor.id))
            .header("Authorization", bearer(db, &owner).await)
            .body(Body::empty())
            .unwrap();
        let (status, _, body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let summary: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(summary["created"], 0, "{summary}");
        assert_eq!(summary["queued"], 0, "{summary}");

        assert!(
            find_task(db, queue::KIND_HASH, &row.id.to_string())
                .await
                .is_none(),
            "no re-hash queued"
        );
        let after = common::run_task(db, &hash, queue::KIND_METADATA, "").await;
        assert_eq!(after.id, processed.id);
        assert_eq!(after.attempts, processed.attempts, "not processed again");
        chmod(&root.join("keep/file.txt"), 0o644);
        std::fs::remove_dir_all(root).ok();
    });
}

/// Re-arming a running task leaves it leased (no second claimer runs it at
/// the same time) and marks it for a re-run: completing it puts it back to
/// `pending`. Renewing a lease extends it and keeps completion working.
#[test]
fn rearm_while_leased_reruns_after_completion_and_leases_renew() {
    runtime().block_on(async {
        let db = test_db().await;
        let kind = format!("test-rearm-{}", uniq());
        let kinds = [kind.as_str()];
        let enqueue = |on_existing| {
            queue::enqueue(db, b"rearm", &kind, serde_json::json!({}), "", on_existing)
        };
        enqueue(queue::OnExisting::Keep).await.unwrap();
        let mut held = queue::claim(db, &kinds, None, 1).await.unwrap().remove(0);

        let before = held.lease_until;
        assert!(queue::renew(db, &mut held).await.unwrap(), "lease renewed");
        assert!(held.lease_until >= before);

        enqueue(queue::OnExisting::Rearm).await.unwrap();
        let t = find_task(db, &kind, "").await.unwrap();
        assert_eq!(t.status, "leased", "a running task stays leased");
        assert_eq!(t.lease_until, held.lease_until);
        assert!(
            queue::claim(db, &kinds, None, 1).await.unwrap().is_empty(),
            "no second claim while running"
        );

        queue::complete(db, &held).await.unwrap();
        let t = find_task(db, &kind, "").await.unwrap();
        assert_eq!(t.status, "pending", "re-armed while running: runs again");
        let mut again = queue::claim(db, &kinds, None, 1).await.unwrap().remove(0);
        assert_eq!(again.attempts, 1);
        queue::complete(db, &again).await.unwrap();
        assert_eq!(find_task(db, &kind, "").await.unwrap().status, "done");

        // A lease that is not the held one (lost) cannot be renewed.
        enqueue(queue::OnExisting::Rearm).await.unwrap();
        again = queue::claim(db, &kinds, None, 1).await.unwrap().remove(0);
        again.lease_until = again.lease_until.map(|t| t - chrono::Duration::seconds(1));
        assert!(!queue::renew(db, &mut again).await.unwrap(), "lease lost");
    });
}

/// A new reference to content whose processing gave up (`failed`) re-arms
/// it; a `done` or still queued task is left alone.
#[test]
fn enqueue_content_rearms_only_failed_tasks() {
    runtime().block_on(async {
        let db = test_db().await;
        let hash = format!("rearm-failed-{}", uniq()).into_bytes();
        let set_status = |status: &'static str| {
            let hash = hash.clone();
            async move {
                db.execute_raw(Statement::from_sql_and_values(
                    sea_orm::DbBackend::Postgres,
                    "UPDATE task SET status = $2, attempts = 5, last_error = 'boom' \
                     WHERE hash = $1 AND kind = 'metadata'",
                    [hash.into(), status.into()],
                ))
                .await
                .unwrap();
            }
        };
        let metadata = || async {
            task::Entity::find()
                .filter(task::Column::Hash.eq(hash.clone()))
                .filter(task::Column::Kind.eq(queue::KIND_METADATA))
                .one(db)
                .await
                .unwrap()
                .expect("metadata task")
        };
        queue::enqueue_content(db, &hash, "application/octet-stream")
            .await
            .unwrap();

        set_status("done").await;
        queue::enqueue_content(db, &hash, "application/octet-stream")
            .await
            .unwrap();
        assert_eq!(metadata().await.status, "done", "done stays done");

        set_status("pending").await;
        queue::enqueue_content(db, &hash, "application/octet-stream")
            .await
            .unwrap();
        assert_eq!(metadata().await.attempts, 5, "a queued task is kept");

        set_status("failed").await;
        queue::enqueue_content(db, &hash, "application/octet-stream")
            .await
            .unwrap();
        let t = metadata().await;
        assert_eq!(t.status, "pending", "failed is re-armed: {t:?}");
        assert_eq!(t.attempts, 0);
        assert!(t.last_error.is_none());
        queue::delete_for_hashes(db, std::slice::from_ref(&hash))
            .await
            .unwrap();
    });
}

/// `POST /hash/{path}?mode=force` re-arms the done metadata task of the
/// file's content.
#[test]
fn force_hash_rearms_the_metadata_task() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "force", "pw").await;
        let mut admin: byteburrow::entity::user::ActiveModel = owner.clone().into();
        admin.admin = sea_orm::Set(true);
        sea_orm::ActiveModelTrait::update(admin, db).await.unwrap();
        let (stor, root) = make_storage(db, &owner).await;
        let content = format!("force me {}", uniq());
        let row = Storage::new(stor.clone())
            .put_bytes(db, "f.txt", content.as_bytes())
            .await
            .unwrap();
        let hash = row.hash.clone().unwrap();
        let done = common::run_task(db, &hash, queue::KIND_METADATA, "").await;
        assert_eq!(done.status, "done");

        let app = byteburrow::web::routes().with_state(make_state(db.clone()));
        let req = Request::builder()
            .method("POST")
            .uri(format!(
                "/api/storage/{}/hash?path=f.txt&mode=force",
                stor.id
            ))
            .header("Authorization", bearer(db, &owner).await)
            .body(Body::empty())
            .unwrap();
        let (status, _, body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let rerun = common::run_task(db, &hash, queue::KIND_METADATA, "").await;
        assert_eq!(rerun.id, done.id);
        assert_eq!(rerun.status, "done");
        // Re-arming stamps `next_attempt_at`, which completion keeps.
        assert!(
            rerun.next_attempt_at > done.next_attempt_at,
            "re-armed and run again: {rerun:?}"
        );
        std::fs::remove_dir_all(root).ok();
    });
}
