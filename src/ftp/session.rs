//! FTP drop logins: [`DropAuth::login`] verifies the credential
//! ([`credential::login`]) and claims the drop's session slot; the
//! [`DropSession`] it returns lives as long as the logged-in control
//! connection. A drop has at most one logged-in session at a time
//! ([`ActiveDrops`], #129).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};

use sea_orm::DatabaseConnection;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

use super::credential::{self, LoginError};
use crate::storage::Expected;
use crate::web::rate_limit::RateLimiter;

/// One logged-in FTP connection of a drop. [`Self::uploads`] — the storage
/// paths this connection stored, with the row each became — is exactly
/// "files uploaded by the same session" (ADR 0018 decision 2: the only ones
/// it may delete or rename). It holds the drop's session [`Slot`] until the
/// connection ends, however it ends.
#[derive(Debug)]
pub struct DropSession {
    pub(super) drop_id: Uuid,
    uploads: HashMap<String, Expected>,
    _slot: Slot,
}

impl DropSession {
    fn new(slot: Slot) -> Self {
        Self {
            drop_id: slot.drop_id,
            uploads: HashMap::new(),
            _slot: slot,
        }
    }

    /// The row this session's upload at `path` became. `DELE`/`RNFR` act
    /// only while the path still holds it: something written there since
    /// (over WebDAV, REST or outside ByteBurrow) is not the session's upload.
    pub(super) fn upload(&self, path: &str) -> Option<Expected> {
        self.uploads.get(path).cloned()
    }

    pub(super) fn record(&mut self, path: String, upload: Expected) {
        self.uploads.insert(path, upload);
    }

    pub(super) fn forget(&mut self, path: &str) {
        self.uploads.remove(path);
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

/// A drop's claimed session slot, given back when dropped: with the
/// session, when its control connection ends — `QUIT`, a disconnect, a
/// reset, the idle timeout.
pub(super) struct Slot {
    drops: ActiveDrops,
    drop_id: Uuid,
}

/// Only its own drop: a session's `Debug` must not list which other drops
/// have a session.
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

/// How a `PASS` ended.
#[derive(Debug)]
pub enum Login {
    /// `230`.
    Ok(DropSession),
    /// A valid credential of a drop with a live session: `421` and the
    /// connection closes (#142). Not a failed login.
    Busy,
    /// `530`: a wrong or unknown credential, a full failure bucket, a drop
    /// that may no longer write its folder, a database error.
    Refused,
}

/// Verifies FTP logins and keeps the drops' session slots.
pub struct DropAuth {
    db: DatabaseConnection,
    limiter: &'static RateLimiter,
    active: ActiveDrops,
}

impl DropAuth {
    pub fn new(db: DatabaseConnection, limiter: &'static RateLimiter) -> Self {
        Self {
            db,
            limiter,
            active: ActiveDrops::default(),
        }
    }

    /// Log `username` in with `password` from `ip`. The raw username is
    /// never logged: a password typed into it would end up in the logs. A
    /// refused login is rate-limited, so the name lookup for the log line
    /// costs at most a bucket's worth of queries.
    pub async fn login(
        &self,
        username: &SecretString,
        password: &SecretString,
        ip: IpAddr,
    ) -> Login {
        let username = username.expose_secret();
        let found = credential::login(
            &self.db,
            self.limiter,
            username,
            password.expose_secret(),
            Some(ip),
        )
        .await;
        match found {
            Ok(found) => {
                // A valid credential: never counted as a failed login.
                let Some(slot) = self.active.claim(found.id) else {
                    tracing::warn!(ftp_drop = %found.name, %ip, "FTP login refused: the drop already has a session");
                    return Login::Busy;
                };
                tracing::info!(ftp_drop = %found.name, %ip, "FTP drop logged in");
                Login::Ok(DropSession::new(slot))
            }
            Err(LoginError::Invalid) => {
                let ftp_drop = credential::loggable_name(&self.db, username).await;
                tracing::warn!(%ftp_drop, %ip, "FTP login failed");
                Login::Refused
            }
            Err(LoginError::RateLimited) => {
                tracing::warn!(%ip, "FTP login refused: too many failed attempts");
                Login::Refused
            }
            Err(LoginError::Denied(e)) => {
                // The credential was valid, so `username` is a drop name.
                let ftp_drop = username.trim().to_ascii_lowercase();
                tracing::warn!(%ftp_drop, %ip, error = ?e, "FTP drop may no longer write its folder");
                Login::Refused
            }
            Err(LoginError::Db(e)) => {
                tracing::error!(error = %e, "FTP login: database error");
                Login::Refused
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_tracks_only_its_own_uploads() {
        let drops = ActiveDrops::default();
        let mut session = DropSession::new(drops.claim(Uuid::from_u128(7)).expect("free"));
        assert_eq!(session.upload("scans/a.pdf"), None);
        let up = Expected {
            id: Uuid::from_u128(9),
            hash: Some(vec![1, 2]),
        };
        session.record("scans/a.pdf".into(), up.clone());
        assert_eq!(session.upload("scans/a.pdf"), Some(up));
        session.forget("scans/a.pdf");
        assert_eq!(session.upload("scans/a.pdf"), None);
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
