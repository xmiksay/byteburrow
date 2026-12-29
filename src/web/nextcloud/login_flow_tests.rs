use super::*;

fn store() -> LoginFlows {
    LoginFlows::new(TTL, 2)
}

#[test]
fn full_flow_grants_once() {
    let flows = store();
    let (login, poll) = flows.start("Pixel".into(), None).expect("start");
    assert_eq!(flows.poll(poll.expose_secret()), Poll::NotReady);
    let view = flows.view(&login).expect("view");
    assert_eq!(view.device, "Pixel");
    assert_eq!(view.origin, None);
    assert_eq!(view.stage, Stage::Started);

    let user = Uuid::from_u128(5);
    let next = flows
        .authenticate(&login, &view.nonce, user, "alice".into())
        .expect("authenticate");
    assert_ne!(next, view.nonce, "nonce rotates");
    // Granting needs the rotated nonce: the old one is spent.
    assert_eq!(flows.grant(&login, &view.nonce), Err(FlowError::Invalid));
    assert_eq!(flows.poll(poll.expose_secret()), Poll::NotReady);
    flows.grant(&login, &next).expect("grant");

    assert_eq!(
        flows.poll(poll.expose_secret()),
        Poll::Granted {
            user_id: user,
            device: "Pixel".into()
        }
    );
    // Single use: the flow is gone.
    assert_eq!(flows.poll(poll.expose_secret()), Poll::NotReady);
    assert!(flows.view(&login).is_none());
}

#[test]
fn steps_out_of_order_and_wrong_tokens_are_refused() {
    let flows = store();
    let (login, _poll) = flows.start("d".into(), None).expect("start");
    let nonce = flows.view(&login).expect("view").nonce;
    assert!(!flows.nonce_ok(&login, "nope"));
    assert!(flows.nonce_ok(&login, &nonce));
    assert_eq!(flows.grant(&login, &nonce), Err(FlowError::Invalid));
    assert_eq!(
        flows.authenticate("unknown", &nonce, Uuid::nil(), "x".into()),
        Err(FlowError::Gone)
    );
    assert_eq!(flows.poll("not-a-poll-token"), Poll::NotReady);
    // The login token is not the poll token.
    assert_eq!(flows.poll(&login), Poll::NotReady);
    flows.cancel(&login, &nonce).expect("cancel");
    assert!(flows.view(&login).is_none());
}

#[test]
fn capacity_and_ttl_bound_the_store() {
    let flows = store();
    let (first, _) = flows.start("a".into(), None).expect("first");
    let (second, _) = flows.start("b".into(), None).expect("second");
    // Full of `Started` flows: the oldest makes room.
    let (third, _) = flows.start("c".into(), None).expect("evicts the oldest");
    assert!(flows.view(&first).is_none(), "oldest evicted");
    assert!(flows.view(&second).is_some());
    // Flows past the browser step are never evicted.
    for login in [&second, &third] {
        let nonce = flows.view(login).expect("view").nonce;
        flows
            .authenticate(login, &nonce, Uuid::nil(), "u".into())
            .expect("authenticate");
    }
    assert_eq!(
        flows.start("d".into(), None).map(drop),
        Err(FlowError::Full)
    );

    let expired = LoginFlows::new(Duration::ZERO, 2);
    let (login, _) = expired.start("a".into(), None).expect("start");
    assert!(expired.view(&login).is_none(), "expired at once");
    expired.start("b".into(), None).expect("room again");
    expired.start("c".into(), None).expect("room again");
}

#[test]
fn device_names_are_sanitized() {
    assert_eq!(device_name(None), "Nextcloud client");
    assert_eq!(device_name(Some("  \t ")), "Nextcloud client");
    assert_eq!(
        device_name(Some("Mozilla/5.0 (Android)\r\n Nextcloud-android/3.30")),
        "Mozilla/5.0 (Android) Nextcloud-android/3.30"
    );
    assert_eq!(device_name(Some(&"ž".repeat(150))).chars().count(), 100);
}

#[test]
fn the_origin_and_age_are_shown() {
    let flows = store();
    let (login, _) = flows
        .start("d".into(), Some("192.0.2.7".into()))
        .expect("start");
    let view = flows.view(&login).expect("view");
    assert_eq!(view.origin.as_deref(), Some("192.0.2.7"));
    assert_eq!(ago(view.age), "just now");
    assert_eq!(ago(Duration::from_secs(61)), "1 minute ago");
    assert_eq!(ago(Duration::from_secs(5 * 60 + 3)), "5 minutes ago");
}

#[test]
fn one_network_holds_at_most_per_origin_started_flows() {
    let flows = LoginFlows::new(TTL, 100);
    let mut logins = Vec::new();
    for i in 0..PER_ORIGIN + 2 {
        // Different hosts of one IPv6 /64 count as one network.
        let ip = format!("2001:db8:1:2::{i:x}");
        logins.push(flows.start("d".into(), Some(ip)).expect("start").0);
    }
    let alive = logins.iter().filter(|l| flows.view(l).is_some()).count();
    assert_eq!(alive, PER_ORIGIN);
    assert!(flows.view(&logins[0]).is_none(), "oldest evicted first");
    // Another network and an unknown origin are unaffected.
    flows
        .start("d".into(), Some("192.0.2.1".into()))
        .expect("other network");
    flows.start("d".into(), None).expect("no origin");
    assert_eq!(flows.inner.lock().expect("lock").len(), PER_ORIGIN + 2);
}

#[test]
fn origin_keys_group_ipv6_by_prefix() {
    assert_eq!(origin_key("192.0.2.7"), "192.0.2.7");
    assert_eq!(origin_key("2001:db8:1:2::5"), "2001:db8:1:2::/64");
    assert_eq!(
        origin_key("2001:db8:1:2:aaaa:bbbb:cccc:dddd"),
        "2001:db8:1:2::/64"
    );
    assert_eq!(origin_key("not an ip"), "not an ip");
}

#[test]
fn one_user_holds_at_most_per_user_signed_in_flows() {
    let flows = LoginFlows::new(TTL, 100);
    let user = Uuid::from_u128(9);
    let mut logins = Vec::new();
    for _ in 0..PER_USER + 2 {
        let (login, _) = flows.start("d".into(), None).expect("start");
        let nonce = flows.view(&login).expect("view").nonce;
        flows
            .authenticate(&login, &nonce, user, "u".into())
            .expect("authenticate");
        logins.push(login);
    }
    let alive: Vec<_> = logins.iter().filter(|l| flows.view(l).is_some()).collect();
    assert_eq!(alive.len(), PER_USER);
    assert!(flows.view(&logins[0]).is_none(), "oldest evicted first");
    assert!(flows.view(&logins[PER_USER + 1]).is_some(), "newest kept");
    // Another user's signed-in flow is unaffected.
    let (other, _) = flows.start("d".into(), None).expect("start");
    let nonce = flows.view(&other).expect("view").nonce;
    flows
        .authenticate(&other, &nonce, Uuid::from_u128(10), "v".into())
        .expect("authenticate");
    assert!(flows.view(&other).is_some());
    assert_eq!(flows.inner.lock().expect("lock").len(), PER_USER + 1);
}
