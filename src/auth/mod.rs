use uuid::Uuid;
pub mod app_password;
pub mod basic;
mod extract;
pub mod worker;

pub(crate) use extract::{client_ip, extract_token, resolve_ip_address};

use crate::entity::{group, token, user};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{Duration, Utc};
use sea_orm::{ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Set};

// ============================================================================
// Error Types
// ============================================================================

#[derive(Debug)]
pub enum AuthError {
    InvalidToken,
    TokenExpired,
    InvalidCredentials,
    MissingCredentials,
    UserDisabled,
    /// Generating a fresh random token failed (RNG unavailable).
    TokenGenerationFailed,
    /// Hashing a password with Argon2id failed.
    PasswordHashFailed,
    /// Too many failed password attempts for this client IP or username
    /// (429 + `Retry-After`, ADR 0013).
    RateLimited {
        retry_after_secs: u64,
    },
    DbError(sea_orm::DbErr),
}

impl From<sea_orm::DbErr> for AuthError {
    fn from(err: sea_orm::DbErr) -> Self {
        AuthError::DbError(err)
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            AuthError::RateLimited { retry_after_secs } => {
                return crate::web::rate_limited(retry_after_secs).into_response();
            }
            AuthError::InvalidCredentials => (StatusCode::UNAUTHORIZED, "Invalid credentials"),
            AuthError::InvalidToken => (StatusCode::UNAUTHORIZED, "Invalid token"),
            AuthError::TokenExpired => (StatusCode::UNAUTHORIZED, "Token expired"),
            AuthError::MissingCredentials => (
                StatusCode::UNAUTHORIZED,
                "Missing authentication credentials",
            ),
            AuthError::UserDisabled => (StatusCode::FORBIDDEN, "User account is disabled"),
            AuthError::TokenGenerationFailed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to generate token",
            ),
            AuthError::PasswordHashFailed => {
                (StatusCode::INTERNAL_SERVER_ERROR, "Failed to hash password")
            }
            AuthError::DbError(e) => {
                tracing::error!("Database error during authentication: {e}");
                (StatusCode::INTERNAL_SERVER_ERROR, "Database error")
            }
        };

        if status == StatusCode::UNAUTHORIZED {
            (
                status,
                [(
                    axum::http::header::WWW_AUTHENTICATE,
                    "Basic realm=\"Cloud\"",
                )],
                axum::Json(crate::web::ErrorResponse {
                    error: message.to_string(),
                }),
            )
                .into_response()
        } else {
            (
                status,
                axum::Json(crate::web::ErrorResponse {
                    error: message.to_string(),
                }),
            )
                .into_response()
        }
    }
}

// ============================================================================
// Auth Core
// ============================================================================

pub struct Auth {
    pub user: user::Model,
    /// Authenticated with an app password (ADR 0014): data access only, no
    /// credential or admin management — see `app_password::require_session`.
    pub via_app_password: bool,
}

impl Auth {
    /// Keyed hash (HMAC-SHA256 under the token subkey derived from
    /// `BYTEBURROW__SECRET_KEY`) of a high-entropy credential — session
    /// tokens and app passwords are stored and looked up by this value, never
    /// in plaintext. (Share tokens are share identifiers, stored plain —
    /// ADR 0016.)
    /// Not for passwords — see [`Auth::hash_password`].
    pub fn hash_token(token: &str) -> String {
        crate::config::Config::get().secret_key.hash_token(token)
    }

    /// Hash a password with Argon2id and a fresh per-user random salt,
    /// returning a self-describing PHC string (algorithm + params + salt +
    /// hash all encoded together). Argon2 is deliberately expensive (tens of
    /// ms, 19 MiB), so it runs in `spawn_blocking`, never on a runtime worker
    /// — like verification (ADR 0013).
    pub async fn hash_password(password: &str) -> Result<String, AuthError> {
        let password = zeroize::Zeroizing::new(password.to_owned());
        tokio::task::spawn_blocking(move || Self::hash_password_sync(&password))
            .await
            .unwrap_or_else(|e| {
                tracing::error!("password hashing task failed: {e}");
                Err(AuthError::PasswordHashFailed)
            })
    }

    /// [`Auth::hash_password`] on the calling thread — only for code that
    /// is not on an async runtime worker (tests, code outside a runtime).
    #[doc(hidden)]
    pub fn hash_password_sync(password: &str) -> Result<String, AuthError> {
        use argon2::Argon2;
        use argon2::password_hash::PasswordHasher;

        // Fresh 16-byte salt from the OS RNG (`getrandom` feature).
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
            .map_err(|_| AuthError::PasswordHashFailed)
    }

    /// Create Auth from a user model
    pub fn new(user: user::Model) -> Self {
        Self {
            user,
            via_app_password: false,
        }
    }

    // ------------------------------------------------------------------------
    // Authentication Methods
    // ------------------------------------------------------------------------

    /// Authenticate using raw token string
    pub async fn from_token<C: ConnectionTrait>(
        token: &str,
        db: &C,
        user_agent: Option<String>,
        ip_address: Option<String>,
    ) -> Result<Self, AuthError> {
        let token_hash = Self::hash_token(token);

        let token = token::Entity::find_by_id(token_hash)
            .one(db)
            .await?
            .ok_or(AuthError::InvalidToken)?;

        // Check if token is expired
        if token.expires_at < Utc::now() {
            return Err(AuthError::TokenExpired);
        }

        let user = user::Entity::find_by_id(token.user_id)
            .one(db)
            .await?
            .ok_or(AuthError::InvalidToken)?;

        if !user.enabled {
            return Err(AuthError::UserDisabled);
        }

        // Update last activity timestamp, user agent, and IP address
        let mut active_token: token::ActiveModel = token.into();
        active_token.last_activity = Set(Some(Utc::now()));
        active_token.user_agent = Set(user_agent);
        active_token.ip_address = Set(ip_address);
        active_token.update(db).await?;

        Ok(Self::new(user))
    }

    /// Authenticate using username and password (no client IP known — the
    /// per-IP failure bucket is skipped; see [`basic::authenticate`]).
    pub async fn from_user_password<C: ConnectionTrait>(
        username: &str,
        password: &str,
        db: &C,
    ) -> Result<Self, AuthError> {
        basic::authenticate(db, username, password, None)
            .await
            .map(Self::new)
    }

    // ------------------------------------------------------------------------
    // Token Management
    // ------------------------------------------------------------------------

    /// Create a new authentication token
    pub async fn create_token<C: ConnectionTrait>(
        &self,
        db: &C,
        user_agent: Option<String>,
        ip_address: Option<String>,
    ) -> Result<String, AuthError> {
        let config = crate::config::Config::get();

        // KISS-7: generate `token_length` random bytes and hex-encode them,
        // giving a token of length `2 * token_length`. We previously
        // concatenated N UUIDs and truncated — a single `getrandom` fill is
        // both simpler and cryptographically sound.
        //
        // `token_length` is interpreted as the *raw* byte count to match the
        // historical effective entropy (the UUID loop produced ~32 hex chars
        // per UUID and was truncated to `token_length`, so the final token had
        // `token_length` hex chars ≈ `token_length/2` bytes of entropy). To
        // keep the generated token length equal to the configured
        // `token_length`, we produce `ceil(token_length / 2)` random bytes.
        let byte_count = config.token_length.div_ceil(2);
        let mut buf = vec![0u8; byte_count];
        // getrandom::fill writes random bytes into the buffer or returns an
        // error; on supported platforms (Linux getrandom, /dev/urandom, etc.)
        // it cannot fail in practice for non-huge sizes.
        getrandom::fill(&mut buf).map_err(|_| AuthError::TokenGenerationFailed)?;
        let raw_token = hex::encode(&buf);

        let now = Utc::now();

        let token = token::ActiveModel {
            nonce: Set(Self::hash_token(&raw_token)),
            user_id: Set(self.user.id),
            expires_at: Set(now + Duration::days(config.token_expiration_days)),
            user_agent: Set(user_agent),
            ip_address: Set(ip_address),
            last_activity: Set(Some(now)),
            created_at: Set(now),
        };

        token.insert(db).await?;

        Ok(raw_token)
    }

    /// Update the last activity timestamp for a token
    pub async fn update_token_activity<C: ConnectionTrait>(
        token_str: &str,
        db: &C,
    ) -> Result<(), AuthError> {
        let token_hash = Self::hash_token(token_str);

        let token_record = token::Entity::find_by_id(token_hash).one(db).await?;

        if let Some(token) = token_record {
            let mut active_token: token::ActiveModel = token.into();
            active_token.last_activity = Set(Some(Utc::now()));
            active_token.update(db).await?;
        }

        Ok(())
    }

    /// Revoke (delete) a token
    pub async fn revoke_token<C: ConnectionTrait>(
        token_str: &str,
        db: &C,
    ) -> Result<(), AuthError> {
        let token_hash = Self::hash_token(token_str);
        token::Entity::delete_by_id(token_hash).exec(db).await?;
        Ok(())
    }

    /// Revoke all tokens for the current user
    pub async fn revoke_all_tokens<C: ConnectionTrait>(&self, db: &C) -> Result<(), AuthError> {
        Self::revoke_all_tokens_by_user_id(self.user.id, db).await
    }

    /// Revoke all tokens for a given user id (used after a password change,
    /// which may be performed by an admin on behalf of another user).
    pub async fn revoke_all_tokens_by_user_id<C: ConnectionTrait>(
        user_id: Uuid,
        db: &C,
    ) -> Result<(), AuthError> {
        token::Entity::delete_many()
            .filter(token::Column::UserId.eq(user_id))
            .exec(db)
            .await?;
        Ok(())
    }
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Check if a user exists by ID
pub async fn user_exists<C: ConnectionTrait>(
    user_id: Uuid,
    db: &C,
) -> Result<bool, sea_orm::DbErr> {
    let user = user::Entity::find_by_id(user_id).one(db).await?;
    Ok(user.is_some())
}

/// Check if a group exists by ID
pub async fn group_exists<C: ConnectionTrait>(
    group_id: Uuid,
    db: &C,
) -> Result<bool, sea_orm::DbErr> {
    let group = group::Entity::find_by_id(group_id).one(db).await?;
    Ok(group.is_some())
}

#[cfg(test)]
pub(crate) mod tests;
