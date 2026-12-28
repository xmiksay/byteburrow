//! The WebDAV lock manager (RFC 4918 §6): an in-process `HashMap` for
//! request-time speed, shadowed to the `dav_lock` table for restart
//! durability (C4), plus the `Timeout` / `If` header parsing it needs.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};
use uuid::Uuid;

use axum::http::HeaderValue;

/// A held WebDAV lock. RFC 4918 §6.4.
#[derive(Debug, Clone)]
pub struct Lock {
    pub token: String,
    pub root: String, // href being locked
    pub depth: u8,    // 0 or infinity(255)
    pub owner: String,
    /// User that owns this lock — used for token-ownership enforcement
    /// on UNLOCK and write operations (C4 Part A).
    pub user_id: Uuid,
    pub expires: SystemTime,
}

/// In-memory lock token store. Scoped per-storage by keying on
/// `<storage_id>:<path>`. This is intentionally process-local: sufficient for
/// a single-node deployment; a multi-node deployment would need a shared
/// store (Redis / DB), which is out of scope for this issue.
pub struct LockManager {
    locks: Mutex<HashMap<String, Vec<Lock>>>,
}

static LOCKS: OnceLock<LockManager> = OnceLock::new();

fn locks() -> &'static LockManager {
    LOCKS.get_or_init(|| LockManager {
        locks: Mutex::new(HashMap::new()),
    })
}

impl LockManager {
    fn key(storage_id: Uuid, path: &str) -> String {
        format!("{}:{}", storage_id, path.trim_matches('/'))
    }

    /// Acquire a lock. Returns the lock token to return to the client (in the
    /// `Lock-Token` header, wrapped in `<>`).
    ///
    /// `user_id` binds the lock to its owner (C4 Part A).
    pub fn lock(
        storage_id: Uuid,
        path: &str,
        owner: String,
        depth: u8,
        timeout_secs: u64,
        user_id: Uuid,
    ) -> String {
        let token = format!("opaquelocktoken:{}", uuid::Uuid::new_v4().hyphenated());
        let lock = Lock {
            token: token.clone(),
            root: path.to_string(),
            depth,
            owner,
            user_id,
            expires: SystemTime::now() + Duration::from_secs(timeout_secs),
        };
        let key = Self::key(storage_id, path);
        let mut map = locks().locks.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(key).or_default().push(lock);
        token
    }

    /// Release a lock. Returns true if a matching lock was removed.
    ///
    /// Only the lock's owner (or an admin) may release it (C4 Part A).
    pub fn unlock(
        storage_id: Uuid,
        path: &str,
        token: &str,
        user_id: Uuid,
        is_admin: bool,
    ) -> bool {
        let key = Self::key(storage_id, path);
        let mut map = locks().locks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = map.get_mut(&key) {
            let before = list.len();
            list.retain(|l| !(l.token == token && (l.user_id == user_id || is_admin)));
            return list.len() != before;
        }
        false
    }

    /// Return the active lock for `path`, if any (ignoring expired ones and
    /// pruning them as a side effect).
    pub fn active(storage_id: Uuid, path: &str) -> Option<Lock> {
        let key = Self::key(storage_id, path);
        let mut map = locks().locks.lock().unwrap_or_else(|e| e.into_inner());
        let now = SystemTime::now();
        if let Some(list) = map.get_mut(&key) {
            list.retain(|l| l.expires > now);
            return list.first().cloned();
        }
        None
    }

    /// Return all active locks whose `root` covers `path` — i.e. the lock on
    /// `path` itself plus locks on ancestor directories whose depth is
    /// infinity (they lock the whole subtree). Used by write enforcement
    /// (C4 Part B).
    pub fn active_locks_covering(storage_id: Uuid, path: &str) -> Vec<Lock> {
        let map = locks().locks.lock().unwrap_or_else(|e| e.into_inner());
        let now = SystemTime::now();
        let normalized = path.trim_matches('/');
        let mut covering = Vec::new();
        for (key, list) in map.iter() {
            let Some((sid_str, lock_path)) = key.split_once(':') else {
                continue;
            };
            if sid_str.parse::<Uuid>().ok() != Some(storage_id) {
                continue;
            }
            let lock_path = lock_path.trim_matches('/');
            // Exact match or storage-root lock always covers.
            let exact = lock_path == normalized;
            let root_lock = lock_path.is_empty();
            // Ancestor lock: normalized starts with `lock_path/`.
            let ancestor = !exact && !root_lock && normalized.starts_with(&format!("{lock_path}/"));

            if !exact && !root_lock && !ancestor {
                continue;
            }
            for l in list {
                if l.expires <= now {
                    continue;
                }
                // Depth-0 locks only cover their exact path, not descendants.
                if (ancestor || root_lock) && !exact && l.depth != 255 {
                    continue;
                }
                covering.push(l.clone());
            }
        }
        covering
    }
}

// ---------------------------------------------------------------------------
// Lock write-enforcement + persistence (C4 Parts B & C)
// ---------------------------------------------------------------------------

/// A lock that blocks a write operation (returned by [`check_lock_for_write`]).
#[derive(Debug, Clone)]
pub struct LockConflict {
    pub lock: Lock,
}

/// Check whether `user_id` may mutate `path` under the currently active
/// locks (C4 Part B). Returns `Ok(())` when nothing blocks the write, or
/// `Err(LockConflict)` when an exclusive lock held by ANOTHER user blocks it
/// and the request's `If` header does not present that lock's token. Admins
/// bypass all locks.
pub fn check_lock_for_write(
    storage_id: Uuid,
    path: &str,
    user_id: Uuid,
    is_admin: bool,
    if_header_tokens: &[String],
) -> Result<(), LockConflict> {
    for lock in LockManager::active_locks_covering(storage_id, path) {
        if is_admin || lock.user_id == user_id {
            continue;
        }
        if if_header_tokens.iter().any(|t| t == &lock.token) {
            continue;
        }
        return Err(LockConflict { lock });
    }
    Ok(())
}

/// Persist a lock to the `dav_lock` table (C4 Part C). Best-effort.
#[allow(clippy::too_many_arguments)]
pub async fn persist_lock(
    db: &sea_orm::DatabaseConnection,
    storage_id: Uuid,
    path: &str,
    depth: u8,
    owner: &str,
    user_id: Uuid,
    expires: SystemTime,
    token: &str,
) {
    use crate::entity::dav_lock;
    let expires_dt = system_time_to_chrono(expires);
    let model = dav_lock::ActiveModel {
        token: sea_orm::Set(token.to_string()),
        storage_id: sea_orm::Set(storage_id),
        path: sea_orm::Set(path.to_string()),
        depth: sea_orm::Set(depth as i16),
        owner: sea_orm::Set(owner.to_string()),
        user_id: sea_orm::Set(user_id),
        expires_at: sea_orm::Set(expires_dt),
        ..Default::default()
    };
    if let Err(e) = sea_orm::ActiveModelTrait::insert(model, db).await {
        tracing::warn!(error = %e, token = %token, "Failed to persist WebDAV lock");
    }
}
pub async fn delete_lock_async(db: &sea_orm::DatabaseConnection, token: &str) {
    use crate::entity::dav_lock;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    if let Err(e) = dav_lock::Entity::delete_many()
        .filter(dav_lock::Column::Token.eq(token))
        .exec(db)
        .await
    {
        tracing::warn!(error = %e, token = %token, "Failed to delete persisted WebDAV lock");
    }
}

/// Rehydrate the in-memory lock map from the `dav_lock` table at startup (C4
/// Part C). Expired rows are pruned and best-effort deleted.
pub async fn load_active_locks(db: &sea_orm::DatabaseConnection) -> Result<(), sea_orm::DbErr> {
    use crate::entity::dav_lock;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    let now = chrono::Utc::now();
    let rows = dav_lock::Entity::find()
        .filter(dav_lock::Column::ExpiresAt.gt(now))
        .all(db)
        .await?;

    let count = rows.len();
    for row in rows {
        let lock = Lock {
            token: row.token,
            root: row.path.clone(),
            depth: row.depth as u8,
            owner: row.owner,
            user_id: row.user_id,
            expires: chrono_to_system_time(row.expires_at),
        };
        let key = LockManager::key(row.storage_id, &row.path);
        let mut map = locks().locks.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(key).or_default().push(lock);
    }

    // Best-effort prune of expired rows.
    let _ = dav_lock::Entity::delete_many()
        .filter(dav_lock::Column::ExpiresAt.lte(now))
        .exec(db)
        .await;

    tracing::info!(count, "Rehydrated WebDAV locks from database");
    Ok(())
}

/// Convert a `SystemTime` to a chrono `DateTime<Utc>` for DB storage.
fn system_time_to_chrono(t: SystemTime) -> chrono::DateTime<chrono::Utc> {
    let secs = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    chrono::DateTime::from_timestamp(secs, 0).unwrap_or_default()
}

/// Convert a chrono `DateTime<Utc>` to `SystemTime`.
fn chrono_to_system_time(t: chrono::DateTime<chrono::Utc>) -> SystemTime {
    let secs = t.timestamp();
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64)
}

/// Parse a WebDAV `Timeout` header value (e.g. `Second-3600`, `Infinite`)
/// into a number of seconds. Defaults to 60 when absent/unparseable.
pub fn parse_timeout(header: Option<&HeaderValue>) -> u64 {
    let Some(v) = header.and_then(|h| h.to_str().ok()) else {
        return 60;
    };
    for part in v.split(',') {
        let part = part.trim();
        if part.eq_ignore_ascii_case("infinite") {
            return 3600 * 24; // we cap infinite at a day
        }
        if let Some(rest) = part.strip_prefix("Second-")
            && let Ok(n) = rest.parse::<u64>()
        {
            return n.min(3600 * 24);
        }
        if let Some(rest) = part.strip_prefix("second-")
            && let Ok(n) = rest.parse::<u64>()
        {
            return n.min(3600 * 24);
        }
    }
    60
}

/// Extract the lock tokens from a client `If` header. RFC 4918 §10.4. We only
/// implement the simple form `(<token>)`.
pub fn if_header_tokens(header: Option<&HeaderValue>) -> Vec<String> {
    let Some(v) = header.and_then(|h| h.to_str().ok()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for part in v.split(')') {
        let t = part.trim().trim_start_matches('(').trim();
        if !t.is_empty() {
            out.push(t.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_roundtrip() {
        let t = LockManager::lock(
            Uuid::from_u128(999_999),
            "/x",
            "owner".into(),
            0,
            60,
            Uuid::from_u128(1),
        );
        assert!(LockManager::active(Uuid::from_u128(999_999), "/x").is_some());
        assert!(LockManager::unlock(
            Uuid::from_u128(999_999),
            "/x",
            &t,
            Uuid::from_u128(1),
            false
        ));
        assert!(LockManager::active(Uuid::from_u128(999_999), "/x").is_none());
    }

    #[test]
    fn timeout_header_parsed() {
        let h = HeaderValue::from_static("Second-3600, Second-60");
        assert_eq!(parse_timeout(Some(&h)), 3600);
        let h2 = HeaderValue::from_static("Infinite");
        assert_eq!(parse_timeout(Some(&h2)), 86400);
        assert_eq!(parse_timeout(None), 60);
    }
}
