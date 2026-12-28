//! Password verification for HTTP Basic auth and `POST /api/user/login`
//! (ADR 0013).
//!
//! DAV clients send Basic credentials on *every* request, and Argon2id is
//! deliberately expensive (tens of ms, 19 MiB) — on the router (ARMv7, 1-2 GB)
//! a sync burst would pin the CPU and stall the async runtime. So:
//!
//! - verification runs in `spawn_blocking`, never on a runtime worker;
//! - a successful verification is cached in memory for [`CACHE_TTL`], keyed by
//!   the HMAC of `username\0password` (never the plaintext), bounded to
//!   [`CACHE_CAPACITY`] entries. A hit still loads the user and requires it to
//!   be enabled with an unchanged password hash, so a password change or a
//!   disable invalidates it at once;
//! - an unknown username still runs one Argon2 verification against
//!   [`DUMMY_HASH`], so response timing does not reveal which usernames exist;
//! - failed verifications are rate-limited per client IP and per username
//!   ([`auth_failure_limiter`]); once over the limit the caller gets 429.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};
use zeroize::Zeroizing;

use super::AuthError;
use crate::entity::user;
use crate::web::rate_limit::{RateLimiter, auth_failure_limiter};

pub const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
pub const CACHE_CAPACITY: usize = 1024;

/// Argon2id PHC hash (default OWASP params, same as `Auth::hash_password`) of
/// a throwaway password, verified against when the username is unknown.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$/cw/tZE+edUx74y5vMsSbw$ItXR07YM0H28sdoBIoC87Ub/cSQ1Cvecaqz6I52VZRI";

/// Signature of the password verifier, injectable so tests can count calls.
pub(crate) type Verifier = fn(&str, &str) -> bool;

#[derive(Clone)]
struct Cached {
    user_id: Uuid,
    password_hash: String,
    inserted: Instant,
}

/// Bounded TTL cache of successful verifications.
pub(crate) struct CredentialCache {
    inner: Mutex<HashMap<String, Cached>>,
    ttl: Duration,
    capacity: usize,
}

impl CredentialCache {
    pub(crate) fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            ttl,
            capacity,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Cached>> {
        // A panic mid-update leaves at worst a stale entry, which every hit
        // re-validates against the DB anyway.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, key: &str) -> Option<Cached> {
        let mut map = self.lock();
        match map.get(key) {
            Some(c) if c.inserted.elapsed() < self.ttl => Some(c.clone()),
            Some(_) => {
                map.remove(key);
                None
            }
            None => None,
        }
    }

    fn insert(&self, key: String, user_id: Uuid, password_hash: String) {
        let mut map = self.lock();
        if !map.contains_key(&key) && map.len() >= self.capacity {
            let ttl = self.ttl;
            map.retain(|_, c| c.inserted.elapsed() < ttl);
            if map.len() >= self.capacity {
                let oldest = map
                    .iter()
                    .min_by_key(|(_, c)| c.inserted)
                    .map(|(k, _)| k.clone());
                if let Some(oldest) = oldest {
                    map.remove(&oldest);
                }
            }
        }
        map.insert(
            key,
            Cached {
                user_id,
                password_hash,
                inserted: Instant::now(),
            },
        );
    }

    fn remove(&self, key: &str) {
        self.lock().remove(key);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().len()
    }
}

fn cache() -> &'static CredentialCache {
    static CACHE: OnceLock<CredentialCache> = OnceLock::new();
    CACHE.get_or_init(|| CredentialCache::new(CACHE_TTL, CACHE_CAPACITY))
}

/// Verify a password against a stored Argon2id PHC hash. Anything that does
/// not parse as a PHC string is rejected (ADR 0009 dropped the legacy SHA-256
/// format). CPU-heavy — call through [`verify_blocking`] from async code.
pub(crate) fn verify_password(password: &str, stored: &str) -> bool {
    use argon2::Argon2;
    use argon2::password_hash::{PasswordVerifier, phc::PasswordHash};

    PasswordHash::new(stored).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

async fn verify_blocking(verify: Verifier, password: &str, stored: &str) -> bool {
    let password = Zeroizing::new(password.to_owned());
    let stored = stored.to_owned();
    tokio::task::spawn_blocking(move || verify(&password, &stored))
        .await
        .unwrap_or_else(|e| {
            tracing::error!("password verification task failed: {e}");
            false
        })
}

/// Authenticate `username`/`password` (Basic auth or login). `client_ip` is
/// the resolved client address (see `resolve_ip_address`); `None` (no peer
/// known — only in-process tests) skips the per-IP bucket.
pub async fn authenticate<C: ConnectionTrait>(
    db: &C,
    username: &str,
    password: &str,
    client_ip: Option<&str>,
) -> Result<user::Model, AuthError> {
    authenticate_with(
        db,
        cache(),
        auth_failure_limiter(),
        verify_password,
        username,
        password,
        client_ip,
    )
    .await
}

pub(crate) async fn authenticate_with<C: ConnectionTrait>(
    db: &C,
    cache: &CredentialCache,
    limiter: &RateLimiter,
    verify: Verifier,
    username: &str,
    password: &str,
    client_ip: Option<&str>,
) -> Result<user::Model, AuthError> {
    let key = super::Auth::hash_token(&format!("{username}\0{password}"));

    // A verified-and-unchanged credential skips Argon2 and the rate limit: a
    // client that already proved the password is not a brute-force attempt.
    if let Some(hit) = cache.get(&key) {
        let user = user::Entity::find_by_id(hit.user_id).one(db).await?;
        match user {
            Some(u) if u.enabled && u.username == username && u.password == hit.password_hash => {
                return Ok(u);
            }
            _ => cache.remove(&key),
        }
    }

    let buckets: Vec<String> = client_ip
        .map(|ip| format!("ip:{ip}"))
        .into_iter()
        .chain(std::iter::once(format!("user:{username}")))
        .collect();
    if buckets.iter().any(|b| limiter.is_limited(b)) {
        return Err(AuthError::RateLimited {
            retry_after_secs: limiter.window().as_secs(),
        });
    }

    let user = user::Entity::find()
        .filter(user::Column::Username.eq(username))
        .one(db)
        .await?;
    let verified = match &user {
        Some(u) => verify_blocking(verify, password, &u.password).await,
        None => {
            verify_blocking(verify, password, DUMMY_HASH).await;
            false
        }
    };
    let user = match user {
        Some(u) if verified => u,
        _ => {
            for b in &buckets {
                limiter.check(b);
            }
            return Err(AuthError::InvalidCredentials);
        }
    };

    if !user.enabled {
        return Err(AuthError::UserDisabled);
    }
    cache.insert(key, user.id, user.password.clone());
    Ok(user)
}

#[cfg(test)]
#[path = "basic_tests.rs"]
mod tests;
