use super::*;

fn store() -> LoginFlows {
    LoginFlows::new(TTL, 2)
}

#[test]
fn full_flow_grants_once() {
    let flows = store();
    let (login, poll) = flows.start("Pixel".into()).expect("start");
    assert_eq!(flows.poll(poll.expose_secret()), Poll::NotReady);
    let view = flows.view(&login).expect("view");
    assert_eq!(view.device, "Pixel");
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
    let (login, _poll) = flows.start("d".into()).expect("start");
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
    flows.start("a".into()).expect("first");
    flows.start("b".into()).expect("second");
    assert_eq!(flows.start("c".into()).map(drop), Err(FlowError::Full));

    let expired = LoginFlows::new(Duration::ZERO, 2);
    let (login, _) = expired.start("a".into()).expect("start");
    assert!(expired.view(&login).is_none(), "expired at once");
    expired.start("b".into()).expect("room again");
    expired.start("c".into()).expect("room again");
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
