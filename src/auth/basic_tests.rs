use super::*;
use crate::auth::Auth;
use crate::test_support;
use sea_orm::{ActiveModelTrait, Set};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

// ---------------------------------------------------------------------------
// Pure: password verification, dummy hash, cache
// ---------------------------------------------------------------------------

#[test]
fn verify_password_accepts_correct_argon2_hash() {
    let hash = Auth::hash_password_sync("hunter2").expect("hashing should succeed");
    assert!(verify_password("hunter2", &hash));
    assert!(!verify_password("wrong-password", &hash));
}

#[test]
fn verify_password_rejects_non_phc_hashes() {
    use sha2::Digest;
    // A legacy-style hex SHA-256 digest of the right password must no longer
    // authenticate.
    let legacy = hex::encode(sha2::Sha256::digest(b"hunter2"));
    assert!(!verify_password("hunter2", &legacy));
    assert!(!verify_password("hunter2", "hunter2"));
    assert!(!verify_password("", ""));
}

/// A PHC string produced by argon2 0.5 must keep verifying after upgrades.
#[test]
fn pre_upgrade_phc_hash_still_verifies() {
    let stored = "$argon2id$v=19$m=19456,t=2,p=1$eBBBvqY2A9FvXqRVU/vt9Q$nNFd+PELhNijXkNEP/SWt0rK7Vd8gWVHERV4kY6IyT4";
    assert!(verify_password("golden-password", stored));
    assert!(!verify_password("golden-passwore", stored));
}

#[test]
fn dummy_hash_is_a_default_params_argon2id_hash() {
    use argon2::password_hash::phc::PasswordHash;
    let parsed = PasswordHash::new(DUMMY_HASH).expect("dummy hash parses");
    assert_eq!(parsed.algorithm.as_str(), "argon2id");
    let params = argon2::Params::try_from(&parsed).expect("params");
    let default = argon2::Params::default();
    assert_eq!(params.m_cost(), default.m_cost());
    assert_eq!(params.t_cost(), default.t_cost());
    assert_eq!(params.p_cost(), default.p_cost());
    // It must never match a guessable password.
    assert!(!verify_password("", DUMMY_HASH));
}

#[test]
fn cache_returns_fresh_entries_and_drops_expired() {
    let cache = CredentialCache::new(Duration::from_secs(60), 8);
    cache.insert("k".into(), Uuid::from_u128(1), "h".into());
    let hit = cache.get("k").expect("hit");
    assert_eq!(
        (hit.user_id, hit.password_hash.as_str()),
        (Uuid::from_u128(1), "h")
    );

    let expired = CredentialCache::new(Duration::ZERO, 8);
    expired.insert("k".into(), Uuid::from_u128(1), "h".into());
    assert!(expired.get("k").is_none());
    assert_eq!(expired.len(), 0, "expired entry is removed on lookup");
}

#[test]
fn cache_is_bounded_and_evicts_oldest() {
    let cache = CredentialCache::new(Duration::from_secs(60), 2);
    cache.insert("a".into(), Uuid::from_u128(1), "h".into());
    cache.insert("b".into(), Uuid::from_u128(2), "h".into());
    cache.insert("c".into(), Uuid::from_u128(3), "h".into());
    assert_eq!(cache.len(), 2);
    assert!(cache.get("a").is_none(), "oldest entry evicted");
    assert!(cache.get("b").is_some());
    assert!(cache.get("c").is_some());
}

// ---------------------------------------------------------------------------
// DB-backed flow with a counting verifier
// ---------------------------------------------------------------------------

static UNIQ: AtomicU32 = AtomicU32::new(0);

async fn make_user(db: &sea_orm::DatabaseConnection, password: &str) -> user::Model {
    let name = format!(
        "basic_unit_{}_{}",
        std::process::id(),
        UNIQ.fetch_add(1, Ordering::Relaxed)
    );
    user::ActiveModel {
        name: Set(name.clone()),
        description: Set(None),
        username: Set(name),
        password: Set(Auth::hash_password_sync(password).expect("hash password")),
        enabled: Set(true),
        admin: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert user")
}

fn fresh() -> (CredentialCache, RateLimiter) {
    (
        CredentialCache::new(CACHE_TTL, CACHE_CAPACITY),
        RateLimiter::new(3, Duration::from_secs(60)),
    )
}

static HIT_CALLS: AtomicUsize = AtomicUsize::new(0);
fn counting_hit(p: &str, s: &str) -> bool {
    HIT_CALLS.fetch_add(1, Ordering::SeqCst);
    verify_password(p, s)
}

#[test]
fn cache_hit_avoids_reverification() {
    crate::auth::tests::init_test_config();
    test_support::runtime().block_on(async {
        let db = test_support::test_db().await;
        let u = make_user(db, "pw-one").await;
        let (cache, limiter) = fresh();
        for _ in 0..3 {
            let got = authenticate_with(
                db,
                &cache,
                &limiter,
                counting_hit,
                &u.username,
                "pw-one",
                None,
            )
            .await
            .expect("authenticates");
            assert_eq!(got.id, u.id);
        }
        assert_eq!(
            HIT_CALLS.load(Ordering::SeqCst),
            1,
            "only the first verifies"
        );
    });
}

static CHANGE_CALLS: AtomicUsize = AtomicUsize::new(0);
fn counting_change(p: &str, s: &str) -> bool {
    CHANGE_CALLS.fetch_add(1, Ordering::SeqCst);
    verify_password(p, s)
}

#[test]
fn password_change_invalidates_cache_entry() {
    crate::auth::tests::init_test_config();
    test_support::runtime().block_on(async {
        let db = test_support::test_db().await;
        let u = make_user(db, "old-pass").await;
        let (cache, limiter) = fresh();
        let auth = |pw: &'static str| {
            authenticate_with(db, &cache, &limiter, counting_change, &u.username, pw, None)
        };
        auth("old-pass").await.expect("old password works");

        let mut am: user::ActiveModel = u.clone().into();
        am.password = Set(Auth::hash_password_sync("new-pass").expect("hash"));
        am.update(db).await.expect("update password");

        let err = auth("old-pass").await.expect_err("old password rejected");
        assert!(matches!(err, AuthError::InvalidCredentials));
        assert_eq!(
            CHANGE_CALLS.load(Ordering::SeqCst),
            2,
            "stale hit falls through to a real verification"
        );
        auth("new-pass").await.expect("new password works");
    });
}

#[test]
fn disabled_user_rejected_on_cache_hit() {
    crate::auth::tests::init_test_config();
    test_support::runtime().block_on(async {
        let db = test_support::test_db().await;
        let u = make_user(db, "pw-dis").await;
        let (cache, limiter) = fresh();
        authenticate_with(
            db,
            &cache,
            &limiter,
            verify_password,
            &u.username,
            "pw-dis",
            None,
        )
        .await
        .expect("enabled user authenticates");

        let mut am: user::ActiveModel = u.clone().into();
        am.enabled = Set(false);
        am.update(db).await.expect("disable user");

        let err = authenticate_with(
            db,
            &cache,
            &limiter,
            verify_password,
            &u.username,
            "pw-dis",
            None,
        )
        .await
        .expect_err("disabled user rejected");
        assert!(matches!(err, AuthError::UserDisabled));
    });
}

static UNKNOWN_CALLS: AtomicUsize = AtomicUsize::new(0);
fn counting_unknown(p: &str, s: &str) -> bool {
    UNKNOWN_CALLS.fetch_add(1, Ordering::SeqCst);
    assert_eq!(
        s, DUMMY_HASH,
        "unknown user verifies against the dummy hash"
    );
    verify_password(p, s)
}

#[test]
fn unknown_user_runs_dummy_verification_and_counts_failure() {
    crate::auth::tests::init_test_config();
    test_support::runtime().block_on(async {
        let db = test_support::test_db().await;
        let (cache, limiter) = fresh();
        let name = format!("basic_unit_missing_{}", std::process::id());
        for _ in 0..3 {
            let err = authenticate_with(db, &cache, &limiter, counting_unknown, &name, "x", None)
                .await
                .expect_err("unknown user rejected");
            assert!(matches!(err, AuthError::InvalidCredentials));
        }
        assert_eq!(UNKNOWN_CALLS.load(Ordering::SeqCst), 3);
        let err = authenticate_with(db, &cache, &limiter, counting_unknown, &name, "x", None)
            .await
            .expect_err("limited");
        assert!(matches!(err, AuthError::RateLimited { .. }));
        assert_eq!(
            UNKNOWN_CALLS.load(Ordering::SeqCst),
            3,
            "no Argon2 once limited"
        );
    });
}
