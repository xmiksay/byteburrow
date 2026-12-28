use super::*;

fn io_err(kind: std::io::ErrorKind) -> anyhow::Error {
    std::io::Error::from(kind).into()
}

fn thread_nice() -> i32 {
    // SAFETY: plain syscalls on the calling thread's own id.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::getpriority(libc::PRIO_PROCESS as _, tid)
    }
}

#[test]
fn lower_priority_is_absolute_and_inherited_threads_stay_at_ten() {
    std::thread::spawn(|| {
        if thread_nice() > JOB_THREAD_NICE {
            return; // already lower than 10: raising needs privileges
        }
        lower_priority();
        assert_eq!(thread_nice(), JOB_THREAD_NICE);
        // A thread spawned from the lowered one (a blocking-pool thread)
        // inherits 10; lowering it again must not stack to 19.
        std::thread::spawn(|| {
            lower_priority();
            assert_eq!(thread_nice(), JOB_THREAD_NICE);
        })
        .join()
        .expect("child thread");
    })
    .join()
    .expect("test thread");
}

#[test]
fn runner_gets_its_own_current_thread_runtime() {
    let runner = TaskRunner::new(DatabaseConnection::default(), 3).expect("runtime");
    assert_eq!(runner.concurrency, 3);
    assert_eq!(
        runner.runtime.handle().runtime_flavor(),
        tokio::runtime::RuntimeFlavor::CurrentThread
    );
    let runner = TaskRunner::new(DatabaseConnection::default(), 0).expect("runtime");
    assert_eq!(runner.concurrency, 1);
}

#[tokio::test]
async fn a_panicking_task_becomes_a_permanent_error() {
    let err = guarded(async { panic!("boom") }).await.unwrap_err();
    assert!(err.to_string().contains("boom"), "{err}");
    assert!(!is_transient(&err));
    guarded(async { Ok(()) }).await.expect("ok passes through");
}

#[test]
fn db_errors_are_transient() {
    let err: anyhow::Error =
        sea_orm::DbErr::ConnectionAcquire(sea_orm::ConnAcquireErr::Timeout).into();
    assert!(is_transient(&err));

    let err: anyhow::Error =
        sea_orm::DbErr::Conn(sea_orm::RuntimeErr::Internal("closed".into())).into();
    assert!(is_transient(&err));

    let err: anyhow::Error = sea_orm::DbErr::Custom("pool saturated".into()).into();
    assert!(is_transient(&err));
}

#[test]
fn record_not_found_is_permanent_even_with_context() {
    let err: anyhow::Error = sea_orm::DbErr::RecordNotFound("storage 1".into()).into();
    assert!(!is_transient(&err));

    let wrapped = anyhow::Error::from(sea_orm::DbErr::RecordNotFound("storage 1".into()))
        .context("looking up storage");
    assert!(!is_transient(&wrapped));
}

#[test]
fn vanished_file_is_permanent_but_other_io_errors_are_transient() {
    assert!(!is_transient(&io_err(std::io::ErrorKind::NotFound)));
    assert!(!is_transient(&io_err(std::io::ErrorKind::IsADirectory)));
    assert!(is_transient(&io_err(std::io::ErrorKind::PermissionDenied)));
    assert!(is_transient(&io_err(std::io::ErrorKind::TimedOut)));
}

#[test]
fn unrecognized_errors_default_to_permanent() {
    assert!(!is_transient(&anyhow::anyhow!("logic bug")));
    let err: anyhow::Error = std::fmt::Error.into();
    assert!(!is_transient(&err));
}

/// A task running longer than several heartbeats keeps its lease (renewed
/// beside the work, not between polls of it) and the final lease is the one
/// the DB has, so `complete` records the outcome.
#[test]
fn a_long_task_keeps_its_lease_and_completes() {
    use crate::test_support::{runtime, test_db};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    runtime().block_on(async {
        let db = test_db().await;
        let hash = uuid::Uuid::new_v4().as_bytes().to_vec();
        queue::enqueue(
            db,
            &hash,
            queue::KIND_METADATA,
            serde_json::json!({}),
            "",
            queue::OnExisting::Keep,
        )
        .await
        .expect("enqueue");
        let id = task::Entity::find()
            .filter(task::Column::Hash.eq(hash.clone()))
            .one(db)
            .await
            .expect("query")
            .expect("task row")
            .id;
        let mut leased = queue::claim(db, &queue::CORE_KINDS, Some(&[id]), 1)
            .await
            .expect("claim");
        let mut task = leased.pop().expect("claimed");
        let first_lease = task.lease_until;

        let beat = Duration::from_millis(40);
        execute_leased(db, &mut task, beat, async {
            tokio::time::sleep(beat * 4).await;
            Ok(())
        })
        .await
        .expect("work ok");

        assert!(task.lease_until > first_lease, "lease was renewed");
        queue::complete(db, &task).await.expect("complete");
        let row = task::Entity::find_by_id(id)
            .one(db)
            .await
            .expect("query")
            .expect("row");
        assert_eq!(row.status, "done");
    });
}
