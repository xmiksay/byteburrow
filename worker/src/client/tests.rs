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
    let running_id = Uuid::from_u128(1);
    let running = HashSet::from([running_id]);
    // Capacity 1 is full, yet the duplicate must not fail the new lease.
    assert_eq!(admit(&running, 1, 1, running_id, true), Admit::Duplicate);
    assert_eq!(
        admit(&running, 1, 1, Uuid::from_u128(2), true),
        Admit::Refuse("over capacity")
    );
    assert_eq!(
        admit(&running, 1, 2, Uuid::from_u128(2), false),
        Admit::Refuse("unsupported kind")
    );
    assert_eq!(admit(&running, 1, 2, Uuid::from_u128(2), true), Admit::Run);
}

#[test]
fn waiting_tasks_leave_the_capacity_up_to_the_wait_budget() {
    // Capacity 1 with its one task waiting on the LLM: room for another.
    let running = HashSet::from([Uuid::from_u128(1)]);
    let busy_now = busy(running.len(), 1, WAITS);
    assert_eq!(busy_now, 0);
    assert_eq!(
        admit(&running, busy_now, 1, Uuid::from_u128(2), true),
        Admit::Run
    );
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
