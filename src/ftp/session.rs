//! libunftp authentication for FTP drops: [`DropAuth`] verifies a login
//! ([`credential::login`]) and turns it into a [`DropSession`], the
//! per-connection "user" every storage-backend call receives. A drop has at
//! most one logged-in session at a time ([`ActiveDrops`], #129).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use libunftp::auth::LoginRefused;
use sea_orm::DatabaseConnection;
use unftp_core::auth::{
    AuthenticationError, Authenticator, Credentials, Principal, UserDetail, UserDetailError,
    UserDetailProvider,
};
use uuid::Uuid;

use super::credential::{self, LoginError};
use crate::storage::Expected;
use crate::web::rate_limit::RateLimiter;

/// One logged-in FTP connection of a drop. libunftp asks the provider for a
/// new one at every login, so [`Self::uploads`] — the storage paths this
/// connection stored, with the row each became — is exactly "files uploaded
/// by the same session" (ADR 0018 decision 2: the only ones it may delete or
/// rename). It holds the drop's session [`Slot`] until libunftp drops it.
#[derive(Debug)]
pub struct DropSession {
    pub(super) drop_id: Uuid,
    uploads: Mutex<HashMap<String, Expected>>,
    _slot: Slot,
}

impl DropSession {
    fn new(slot: Slot) -> Self {
        Self {
            drop_id: slot.drop_id,
            uploads: Mutex::default(),
            _slot: slot,
        }
    }

    fn uploads(&self) -> MutexGuard<'_, HashMap<String, Expected>> {
        // The set is only inserted into and removed from: a panic mid-way
        // cannot leave it inconsistent.
        self.uploads.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The row this session's upload at `path` became. `DELE`/`RNFR` act
    /// only while the path still holds it: something written there since
    /// (over WebDAV, REST or outside ByteBurrow) is not the session's upload.
    pub(super) fn upload(&self, path: &str) -> Option<Expected> {
        self.uploads().get(path).cloned()
    }

    pub(super) fn record(&self, path: String, upload: Expected) {
        self.uploads().insert(path, upload);
    }

    pub(super) fn forget(&self, path: &str) {
        self.uploads().remove(path);
    }
}

/// The drops with a logged-in session on this server: at most one each
/// (#129 — a scanner needs one, and a leaked password cannot run a second
/// session beside the device's).
#[derive(Default, Clone)]
pub(super) struct ActiveDrops(Arc<Mutex<HashSet<Uuid>>>);

impl ActiveDrops {
    fn set(&self) -> MutexGuard<'_, HashSet<Uuid>> {
        // Single inserts and removes: never left half-done by a panic.
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take `drop_id`'s session slot; `None` while another session has it.
    pub(super) fn claim(&self, drop_id: Uuid) -> Option<Slot> {
        self.set().insert(drop_id).then(|| Slot {
            drops: self.clone(),
            drop_id,
        })
    }
}

/// A drop's claimed session slot, given back when dropped. libunftp drops
/// the session's user when the connection ends however it ends — `QUIT`, a
/// disconnect, the idle timeout — and after a refused login.
pub(super) struct Slot {
    drops: ActiveDrops,
    drop_id: Uuid,
}

/// Only its own drop: a session's `Debug` (libunftp's spans) must not list
/// which other drops have a session.
impl fmt::Debug for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Slot")
            .field("drop_id", &self.drop_id)
            .finish()
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.drops.set().remove(&self.drop_id);
    }
}

impl fmt::Display for DropSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ftp-drop:{}", self.drop_id)
    }
}

impl UserDetail for DropSession {}

/// Authenticator and user-detail provider of the FTP server. The principal
/// carries the drop id from one to the other.
pub struct DropAuth {
    db: DatabaseConnection,
    limiter: &'static RateLimiter,
    active: ActiveDrops,
}

impl fmt::Debug for DropAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DropAuth")
    }
}

impl DropAuth {
    pub fn new(db: DatabaseConnection, limiter: &'static RateLimiter) -> Self {
        Self {
            db,
            limiter,
            active: ActiveDrops::default(),
        }
    }
}

#[async_trait]
impl Authenticator for DropAuth {
    async fn authenticate(
        &self,
        username: &str,
        creds: &Credentials,
    ) -> Result<Principal, AuthenticationError> {
        // A missing `PASS` is a failed login like a wrong one: it counts
        // toward the rate-limit buckets (ADR 0013).
        let password = creds.password.as_deref().unwrap_or_default();
        let ip = creds.source_ip;
        match credential::login(&self.db, self.limiter, username, password, Some(ip)).await {
            Ok(found) => {
                tracing::info!(ftp_drop = %found.name, %ip, "FTP drop authenticated");
                Ok(Principal {
                    username: found.id.to_string(),
                })
            }
            // The raw username is never logged: a password typed into it
            // would end up in the logs. A refused login is rate-limited, so
            // the name lookup costs at most a bucket's worth of queries.
            Err(LoginError::Invalid) => {
                let ftp_drop = credential::loggable_name(&self.db, username).await;
                tracing::warn!(%ftp_drop, %ip, "FTP login failed");
                Err(AuthenticationError::BadPassword)
            }
            Err(LoginError::RateLimited) => {
                tracing::warn!(%ip, "FTP login refused: too many failed attempts");
                Err(AuthenticationError::new("too many failed attempts"))
            }
            Err(LoginError::Denied(e)) => {
                // The credential was valid, so `username` is a drop name.
                let ftp_drop = username.trim().to_ascii_lowercase();
                tracing::warn!(%ftp_drop, %ip, error = ?e, "FTP drop may no longer write its folder");
                Err(AuthenticationError::new("access denied"))
            }
            Err(LoginError::Db(e)) => {
                tracing::error!(error = %e, "FTP login: database error");
                Err(AuthenticationError::with_source("database error", e))
            }
        }
    }
}

#[async_trait]
impl UserDetailProvider for DropAuth {
    type User = DropSession;

    async fn provide_user_detail(
        &self,
        principal: &Principal,
    ) -> Result<DropSession, UserDetailError> {
        let drop_id = principal
            .username
            .parse()
            .map_err(|_| UserDetailError::Generic("not an FTP drop id".into()))?;
        // A valid credential: never counted as a failed login. The patched
        // libunftp (vendor/libunftp) answers a `LoginRefused` with 421 and
        // closes the connection.
        let slot = self.active.claim(drop_id).ok_or_else(|| {
            tracing::warn!(%drop_id, "FTP login refused: the drop already has a session");
            UserDetailError::with_source(
                "session limit",
                LoginRefused("The FTP drop already has a session".into()),
            )
        })?;
        tracing::info!(%drop_id, "FTP drop logged in");
        Ok(DropSession::new(slot))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_tracks_only_its_own_uploads() {
        let drops = ActiveDrops::default();
        let session = DropSession::new(drops.claim(Uuid::from_u128(7)).expect("free"));
        assert_eq!(session.upload("scans/a.pdf"), None);
        let up = Expected {
            id: Uuid::from_u128(9),
            hash: Some(vec![1, 2]),
        };
        session.record("scans/a.pdf".into(), up.clone());
        assert_eq!(session.upload("scans/a.pdf"), Some(up));
        session.forget("scans/a.pdf");
        assert_eq!(session.upload("scans/a.pdf"), None);
        assert_eq!(
            session.to_string(),
            format!("ftp-drop:{}", Uuid::from_u128(7))
        );
    }

    #[test]
    fn a_session_debug_names_no_other_drop() {
        let drops = ActiveDrops::default();
        let other = drops.claim(Uuid::from_u128(1)).expect("free");
        let session = DropSession::new(drops.claim(Uuid::from_u128(2)).expect("free"));
        let debug = format!("{session:?}");
        assert!(debug.contains(&Uuid::from_u128(2).to_string()), "{debug}");
        assert!(!debug.contains(&Uuid::from_u128(1).to_string()), "{debug}");
        drop(other);
    }

    #[test]
    fn a_drop_has_one_session_slot_until_the_session_ends() {
        let drops = ActiveDrops::default();
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let session = DropSession::new(drops.claim(a).expect("free"));
        assert!(drops.claim(a).is_none(), "a second session of the drop");
        let other = drops.claim(b).expect("another drop is independent");
        drop(session);
        let again = drops.claim(a).expect("free once the session ended");
        drop((again, other));
        assert!(drops.set().is_empty());
    }
}
