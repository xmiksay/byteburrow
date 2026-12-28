use super::*;
use crate::entity::task;
use crate::test_support::{runtime as shared_runtime, test_db};
use sea_orm::EntityTrait;
use secrecy::SecretString;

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

fn test_url() -> SecretString {
    SecretString::from(crate::test_db_guard::test_database_url())
}

#[test]
fn runner_gets_its_own_current_thread_runtime() {
    assert_eq!(
        runtime().expect("runtime").handle().runtime_flavor(),
        tokio::runtime::RuntimeFlavor::CurrentThread
    );
    let runner = TaskRunner::new(test_url(), 4, 3);
    assert_eq!((runner.pool_size, runner.concurrency), (4, 3));
    assert_eq!(TaskRunner::new(test_url(), 2, 0).concurrency, 1);
}

/// The runner's pool is opened on the runner's own runtime: the runtime
/// that spawned it is gone before the runner claims, and it still runs the
/// task. Stopping it ends the thread (no runner left claiming for the rest
/// of the test process) and reports the cause.
#[test]
fn the_runner_pool_lives_on_its_own_runtime_and_stops() {
    let id = shared_runtime().block_on(async {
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
        use sea_orm::{ColumnTrait, QueryFilter};
        task::Entity::find()
            .filter(task::Column::Hash.eq(hash))
            .one(db)
            .await
            .expect("query")
            .expect("task row")
            .id
    });

    let spawner = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("spawner runtime");
    let handle = spawner
        .block_on(TaskRunner::new(test_url(), 2, 1).only(vec![id]).spawn())
        .expect("runner started");
    drop(spawner);

    shared_runtime().block_on(async {
        let db = test_db().await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let status = task::Entity::find_by_id(id)
                .one(db)
                .await
                .expect("query")
                .expect("row")
                .status;
            if status == "done" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "task still {status}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(handle.stop().await, "stopped");
    });
}

#[tokio::test]
async fn an_unreachable_database_fails_startup() {
    let url = SecretString::from("postgres://127.0.0.1:1/unreachable_test");
    let err = TaskRunner::new(url, 2, 1)
        .spawn()
        .await
        .err()
        .expect("startup fails");
    assert!(
        format!("{err:#}").contains("task runner's database pool"),
        "{err:#}"
    );
}
