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
        parse(r#"{"v":1,"type":"welcome","heartbeat_secs":5}"#).unwrap(),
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
    drop(live);
    assert!(!queued.await.unwrap());
    drop(held);
    let (_live, mut next) = tokio::sync::oneshot::channel::<()>();
    assert!(spawn::wait_permit(&wait, &mut next).await.is_some());
}
