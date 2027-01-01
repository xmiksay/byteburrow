use super::*;

#[test]
fn backoff_doubles_up_to_the_cap() {
    let max = Duration::from_secs(60);
    assert_eq!(
        next_backoff(Duration::from_secs(1), max),
        Duration::from_secs(2)
    );
    assert_eq!(next_backoff(Duration::from_secs(40), max), max);
}

#[test]
fn a_reassigned_running_task_is_ignored_not_refused() {
    // Capacity 1 is full, yet the duplicate must not fail the new lease.
    assert_eq!(admit(true, 1, 1, true), Admit::Duplicate);
    assert_eq!(admit(false, 1, 1, true), Admit::Refuse("over capacity"));
    assert_eq!(admit(false, 1, 2, false), Admit::Refuse("unsupported kind"));
    assert_eq!(admit(false, 1, 2, true), Admit::Run);
}

#[test]
fn waiting_tasks_leave_the_capacity_up_to_the_wait_budget() {
    // Capacity 1 with its one task waiting on the LLM: room for another.
    let busy_now = busy(1, 1, WAITS);
    assert_eq!(busy_now, 0);
    assert_eq!(admit(false, busy_now, 1, true), Admit::Run);
    // Beyond the budget a waiting task counts again; without one, all do.
    assert_eq!(busy(3, 2, 1), 2);
    assert_eq!(busy(2, 1, 0), 2);
    assert_eq!(busy(0, 0, 1), 0);
}

#[test]
fn messages_of_another_version_are_refused() {
    assert!(parse(r#"{"v":2,"type":"welcome","heartbeat_secs":5}"#).is_err());
    assert_eq!(
        parse(r#"{"v":3,"type":"welcome","heartbeat_secs":5}"#).unwrap(),
        CoreMessage::Welcome { heartbeat_secs: 5 }
    );
}

#[tokio::test]
async fn a_gone_task_skips_its_wait_and_leaves_the_permit() {
    let wait = Arc::new(Semaphore::new(WAITS));
    // Alive: it gets the free permit.
    let (live, mut alive) = tokio::sync::oneshot::channel::<()>();
    assert!(spawn::wait_permit(&wait, &mut alive).await.is_some());
    assert!(!spawn::gone(&mut alive));
    drop(live);
    assert!(spawn::gone(&mut alive));

    // Cancelled (or its session ended) with a permit free: it takes none.
    let (live, mut alive) = tokio::sync::oneshot::channel::<()>();
    drop(live);
    assert!(spawn::wait_permit(&wait, &mut alive).await.is_none());
    assert_eq!(wait.available_permits(), WAITS);

    // Queued behind an in-flight call: it gives up when its session ends,
    // so the next session's task gets the permit once the call returns.
    let held = wait.clone().acquire_owned().await.unwrap();
    let (live, mut alive) = tokio::sync::oneshot::channel::<()>();
    let queued = tokio::spawn({
        let wait = wait.clone();
        async move { spawn::wait_permit(&wait, &mut alive).await.is_some() }
    });
    tokio::task::yield_now().await;
    assert!(!queued.is_finished(), "queued behind the held permit");
    drop(live);
    assert!(!queued.await.unwrap());
    drop(held);
    let (_live, mut next) = tokio::sync::oneshot::channel::<()>();
    assert!(spawn::wait_permit(&wait, &mut next).await.is_some());
}

#[test]
fn a_late_event_of_a_cancelled_run_leaves_the_new_run_alone() {
    let task_id = Uuid::from_u128(7);
    let mut running = HashMap::new();
    let (live, _alive) = tokio::sync::oneshot::channel();
    running.insert(
        task_id,
        Running {
            run: 1,
            _live: live,
        },
    );
    assert!(current(&running, task_id, 1));
    // Cancelled, then assigned again: run 2.
    running.remove(&task_id);
    let (live, _alive) = tokio::sync::oneshot::channel();
    running.insert(
        task_id,
        Running {
            run: 2,
            _live: live,
        },
    );
    assert!(!current(&running, task_id, 1), "run 1's late Done is stale");
    assert!(current(&running, task_id, 2));
    assert!(!current(&running, Uuid::from_u128(8), 2));
}

/// A wait whose output is a (valid) empty analyze result; `called` records
/// that it ran, `then` runs inside it.
fn wait_step(
    called: Arc<std::sync::atomic::AtomicBool>,
    then: impl FnOnce() + Send + 'static,
) -> crate::ops::Wait {
    Box::new(move || {
        called.store(true, std::sync::atomic::Ordering::SeqCst);
        then();
        crate::ops::Output::Json(crate::api::TaskResult::Analyze(Default::default()))
    })
}

#[tokio::test]
async fn finish_neither_waits_nor_posts_for_a_gone_task() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let quiet = Duration::from_millis(300);
    let token = secrecy::SecretString::from("bbwrk_test");
    let wait = Arc::new(Semaphore::new(WAITS));
    let task_id = Uuid::from_u128(9);

    // Alive throughout: the output is posted (the stub sees the request).
    let (url, seen) = crate::llm::tests::serve(200, "{}".into(), Duration::ZERO);
    let http = Arc::new(CoreHttp::new(&url, &token));
    let (_live, alive) = tokio::sync::oneshot::channel::<()>();
    let called = Arc::new(AtomicBool::new(false));
    let permit = wait.clone().acquire_owned().await.unwrap();
    let posted = spawn::finish(
        wait_step(called.clone(), || {}),
        task_id,
        http,
        permit,
        alive,
    );
    assert!(posted.await.is_ok());
    assert!(called.load(Ordering::SeqCst));
    let (head, _) = seen.recv_timeout(Duration::from_secs(5)).expect("posted");
    assert!(head.contains(&crate::api::result_path(task_id)), "{head}");

    // Gone before its wait: the wait never runs, nothing is posted.
    let (url, seen) = crate::llm::tests::serve(200, "{}".into(), Duration::ZERO);
    let http = Arc::new(CoreHttp::new(&url, &token));
    let (live, alive) = tokio::sync::oneshot::channel::<()>();
    drop(live);
    let called = Arc::new(AtomicBool::new(false));
    let permit = wait.clone().acquire_owned().await.unwrap();
    let e = spawn::finish(
        wait_step(called.clone(), || {}),
        task_id,
        http,
        permit,
        alive,
    )
    .await
    .unwrap_err();
    assert!(e.lease_lost);
    assert!(!called.load(Ordering::SeqCst));
    assert!(seen.recv_timeout(quiet).is_err(), "nothing posted");

    // Gone during its wait (the session ended mid-call): not posted.
    let (url, seen) = crate::llm::tests::serve(200, "{}".into(), Duration::ZERO);
    let http = Arc::new(CoreHttp::new(&url, &token));
    let (live, alive) = tokio::sync::oneshot::channel::<()>();
    let called = Arc::new(AtomicBool::new(false));
    let permit = wait.clone().acquire_owned().await.unwrap();
    let step = wait_step(called.clone(), move || drop(live));
    let e = spawn::finish(step, task_id, http, permit, alive)
        .await
        .unwrap_err();
    assert!(e.lease_lost);
    assert!(called.load(Ordering::SeqCst));
    assert!(seen.recv_timeout(quiet).is_err(), "nothing posted");
    // Every permit is back.
    assert_eq!(wait.available_permits(), WAITS);
}

#[test]
fn the_hello_announces_the_types_each_op_renders() {
    let ops = crate::ops::all(crate::ops::ThumbnailSettings::default(), None, None);
    let announced = content_types(&ops);
    assert_eq!(
        announced.keys().collect::<Vec<_>>(),
        [crate::api::KIND_THUMBNAILS],
        "only thumbnails announces types"
    );
    let thumbnails = &announced[crate::api::KIND_THUMBNAILS];
    assert!(
        thumbnails.iter().any(|t| t == "image/jpeg")
            && thumbnails.iter().any(|t| t == "model/stl")
            && !thumbnails.iter().any(|t| t == "image/svg+xml"),
        "{thumbnails:?}"
    );
}
