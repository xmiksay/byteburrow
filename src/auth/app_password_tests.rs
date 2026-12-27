use super::*;
use crate::test_support;
use secrecy::ExposeSecret;
use std::sync::atomic::{AtomicU32, Ordering};

// ---------------------------------------------------------------------------
// Pure: token shape, prefix, touch throttle
// ---------------------------------------------------------------------------

#[test]
fn generated_token_has_prefix_and_32_bytes_base64url() {
    use base64::Engine;
    let token = generate().expect("generate");
    let token = token.expose_secret();
    let body = token.strip_prefix(PREFIX).expect("prefixed");
    assert_eq!(body.len(), 43, "32 bytes base64 without padding");
    assert!(!body.contains('='));
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body)
        .expect("base64url");
    assert_eq!(raw.len(), TOKEN_BYTES);
}

#[test]
fn generated_tokens_are_unique() {
    let a = generate().expect("generate");
    let b = generate().expect("generate");
    assert_ne!(a.expose_secret(), b.expose_secret());
}

#[test]
fn prefix_detection() {
    assert!(is_app_password("bbapp_abc"));
    assert!(!is_app_password("hunter2"));
    assert!(!is_app_password("BBAPP_abc"));
    assert!(!is_app_password(""));
}

#[test]
fn touch_only_when_never_used_or_stale() {
    let now = Utc::now();
    assert!(needs_touch(None, now));
    assert!(!needs_touch(Some(now - Duration::seconds(59)), now));
    assert!(needs_touch(
        Some(now - Duration::seconds(TOUCH_INTERVAL_SECS)),
        now
    ));
}

// ---------------------------------------------------------------------------
// DB-backed flow with a private limiter
// ---------------------------------------------------------------------------

static UNIQ: AtomicU32 = AtomicU32::new(0);

async fn make_user(db: &sea_orm::DatabaseConnection) -> user::Model {
    let name = format!(
        "apppw_unit_{}_{}",
        std::process::id(),
        UNIQ.fetch_add(1, Ordering::Relaxed)
    );
    user::ActiveModel {
        name: Set(name.clone()),
        description: Set(None),
        username: Set(name),
        password: Set("not-a-phc-hash".into()),
        enabled: Set(true),
        admin: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert user")
}

fn limiter() -> RateLimiter {
    RateLimiter::new(3, std::time::Duration::from_secs(60))
}

#[test]
fn valid_token_authenticates_and_touches_once_per_interval() {
    crate::auth::tests::init_test_config();
    test_support::runtime().block_on(async {
        let db = test_support::test_db().await;
        let u = make_user(db).await;
        let (row, token) = create(db, u.id, "phone".into()).await.expect("create");
        assert!(row.last_used_at.is_none());
        let lim = limiter();

        let got = authenticate_with(db, &lim, Some(&u.username), token.expose_secret(), None)
            .await
            .expect("basic with owner username");
        assert_eq!(got.id, u.id);
        let first = app_password::Entity::find_by_id(row.id)
            .one(db)
            .await
            .expect("query")
            .expect("row")
            .last_used_at
            .expect("touched");

        authenticate_with(db, &lim, None, token.expose_secret(), None)
            .await
            .expect("bearer");
        let second = app_password::Entity::find_by_id(row.id)
            .one(db)
            .await
            .expect("query")
            .expect("row")
            .last_used_at;
        assert_eq!(second, Some(first), "no second write within the interval");
    });
}

#[test]
fn failures_are_counted_and_limited_but_valid_token_still_passes() {
    crate::auth::tests::init_test_config();
    test_support::runtime().block_on(async {
        let db = test_support::test_db().await;
        let u = make_user(db).await;
        let (_, token) = create(db, u.id, "laptop".into()).await.expect("create");
        let lim = limiter();
        let bogus = format!("{PREFIX}nope");

        for _ in 0..3 {
            let err = authenticate_with(db, &lim, Some(&u.username), &bogus, Some("192.0.2.1"))
                .await
                .expect_err("bogus token");
            assert!(matches!(err, AuthError::InvalidCredentials));
        }
        let err = authenticate_with(db, &lim, Some(&u.username), &bogus, Some("192.0.2.1"))
            .await
            .expect_err("limited");
        assert!(matches!(err, AuthError::RateLimited { .. }));

        // A device that holds a real token is not a guessing attempt.
        authenticate_with(
            db,
            &lim,
            Some(&u.username),
            token.expose_secret(),
            Some("192.0.2.1"),
        )
        .await
        .expect("valid token unaffected by full buckets");
    });
}

#[test]
fn wrong_username_and_disabled_owner_are_rejected() {
    crate::auth::tests::init_test_config();
    test_support::runtime().block_on(async {
        let db = test_support::test_db().await;
        let u = make_user(db).await;
        let other = make_user(db).await;
        let (_, token) = create(db, u.id, "tablet".into()).await.expect("create");
        let lim = limiter();

        let err = authenticate_with(db, &lim, Some(&other.username), token.expose_secret(), None)
            .await
            .expect_err("wrong username");
        assert!(matches!(err, AuthError::InvalidCredentials));

        let mut am: user::ActiveModel = u.clone().into();
        am.enabled = Set(false);
        am.update(db).await.expect("disable");
        let err = authenticate_with(db, &lim, None, token.expose_secret(), None)
            .await
            .expect_err("disabled owner");
        assert!(matches!(err, AuthError::InvalidCredentials));
    });
}

// ---------------------------------------------------------------------------
// Wiring: failures land in the same global buckets as account passwords
// ---------------------------------------------------------------------------

fn header_parts(value: &str) -> Parts {
    axum::http::Request::builder()
        .header(axum::http::header::AUTHORIZATION, value)
        .body(())
        .expect("request")
        .into_parts()
        .0
}

fn basic_header(username: &str, password: &str) -> String {
    use base64::Engine;
    let raw = format!("{username}:{password}");
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(raw)
    )
}

/// Send bogus app passwords through `authenticate_header` until it answers
/// 429, so the global limiter's bucket is full.
async fn exhaust<C: ConnectionTrait>(db: &C, header: &str, ip: &str) {
    for _ in 0..100 {
        let mut parts = header_parts(header);
        match authenticate_header(&mut parts, db, Some(ip)).await {
            Err(AuthError::RateLimited { .. }) => return,
            Err(AuthError::InvalidCredentials) => {}
            other => panic!(
                "unexpected result: {:?}",
                other.map(|a| a.map(|a| a.user.id))
            ),
        }
    }
    panic!("bucket never filled");
}

#[test]
fn basic_app_password_failures_fill_the_account_password_buckets() {
    crate::auth::tests::init_test_config();
    test_support::runtime().block_on(async {
        let db = test_support::test_db().await;
        let n = UNIQ.fetch_add(1, Ordering::Relaxed);
        let username = format!("apppw_shared_user_{}_{n}", std::process::id());
        let bogus = format!("{PREFIX}nope");
        exhaust(db, &basic_header(&username, &bogus), &format!("ip-a-{n}")).await;

        // Same username, fresh IP: the account-password path is limited by
        // the `user:` bucket the app-password failures filled.
        let err = basic::authenticate(db, &username, "pw", Some(&format!("ip-b-{n}")))
            .await
            .expect_err("limited");
        assert!(matches!(err, AuthError::RateLimited { .. }));
    });
}

#[test]
fn bearer_app_password_failures_fill_the_account_password_ip_bucket() {
    crate::auth::tests::init_test_config();
    test_support::runtime().block_on(async {
        let db = test_support::test_db().await;
        let n = UNIQ.fetch_add(1, Ordering::Relaxed);
        let ip = format!("ip-bearer-{}-{n}", std::process::id());
        exhaust(db, &format!("Bearer {PREFIX}nope"), &ip).await;

        let err = basic::authenticate(db, &format!("apppw_other_{n}"), "pw", Some(&ip))
            .await
            .expect_err("limited");
        assert!(matches!(err, AuthError::RateLimited { .. }));
    });
}
