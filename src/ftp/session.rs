//! libunftp authentication for FTP drops: [`DropAuth`] verifies a login
//! ([`credential::login`]) and turns it into a [`DropSession`], the
//! per-connection "user" every storage-backend call receives.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use sea_orm::DatabaseConnection;
use unftp_core::auth::{
    AuthenticationError, Authenticator, Credentials, Principal, UserDetail, UserDetailError,
    UserDetailProvider,
};
use uuid::Uuid;

use super::credential::{self, LoginError};
use crate::web::rate_limit::RateLimiter;

/// One logged-in FTP connection of a drop. libunftp asks the provider for a
/// new one at every login, so [`Self::uploads`] — the storage paths this
/// connection stored, with the row each became — is exactly "files uploaded
/// by the same session" (ADR 0018 decision 2: the only ones it may delete or
/// rename).
#[derive(Debug)]
pub struct DropSession {
    pub(super) drop_id: Uuid,
    uploads: Mutex<HashMap<String, Upload>>,
}

/// The `entry` row an upload of this session created. `DELE`/`RNFR` act only
/// while the row at the path is still this one with these bytes: something
/// else written there since (over WebDAV, REST or outside ByteBurrow) is not
/// the session's upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Upload {
    pub id: Uuid,
    pub hash: Option<Vec<u8>>,
}

impl DropSession {
    pub(super) fn new(drop_id: Uuid) -> Self {
        Self {
            drop_id,
            uploads: Mutex::default(),
        }
    }

    fn uploads(&self) -> MutexGuard<'_, HashMap<String, Upload>> {
        // The set is only inserted into and removed from: a panic mid-way
        // cannot leave it inconsistent.
        self.uploads.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn upload(&self, path: &str) -> Option<Upload> {
        self.uploads().get(path).cloned()
    }

    pub(super) fn record(&self, path: String, upload: Upload) {
        self.uploads().insert(path, upload);
    }

    pub(super) fn forget(&self, path: &str) {
        self.uploads().remove(path);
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
}

impl fmt::Debug for DropAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DropAuth")
    }
}

impl DropAuth {
    pub fn new(db: DatabaseConnection, limiter: &'static RateLimiter) -> Self {
        Self { db, limiter }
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
                tracing::info!(ftp_drop = %found.name, %ip, "FTP drop logged in");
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
        Ok(DropSession::new(drop_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_tracks_only_its_own_uploads() {
        let session = DropSession::new(Uuid::from_u128(7));
        assert_eq!(session.upload("scans/a.pdf"), None);
        let up = Upload {
            id: Uuid::from_u128(9),
            hash: Some(vec![1, 2]),
        };
        session.record("scans/a.pdf".into(), up.clone());
        assert_eq!(session.upload("scans/a.pdf"), Some(up));
        assert_eq!(
            DropSession::new(Uuid::from_u128(7)).upload("scans/a.pdf"),
            None
        );
        session.forget("scans/a.pdf");
        assert_eq!(session.upload("scans/a.pdf"), None);
        assert_eq!(
            session.to_string(),
            format!("ftp-drop:{}", Uuid::from_u128(7))
        );
    }
}
