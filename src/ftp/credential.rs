//! FTP drop credentials (ADR 0018 decision 2, #96).
//!
//! A drop is a named, upload-only credential of its owner bound to one
//! folder of one storage. Its name is also the FTP username: lowercase
//! `[a-z0-9._-]`, at most [`NAME_MAX_LEN`] characters, unique — printers
//! store it in a short settings field. The password is [`PASSWORD_LEN`]
//! random alphanumerics (~143 bits, no prefix: printers often cap the field
//! length); only its keyed hash (`Auth::hash_token`, ADR 0009) is stored, so
//! a login is one indexed lookup — no Argon2. Being a separate table, a
//! drop is never valid for Basic, DAV, the API, Nextcloud or workers, and
//! account or app passwords are never valid over FTP.
//!
//! The owner must have write access to the folder: checked at create, at
//! every login and before every FTP operation ([`authorize`]), so a revoked
//! drop, a disabled owner or lost access stops it at once.

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set, SqlErr,
};
use secrecy::{ExposeSecret, SecretString};
use std::net::IpAddr;
use uuid::Uuid;

use crate::auth::Auth;
use crate::entity::{ftp_drop, storage as storage_entity, user};
use crate::storage::Storage;
use crate::web::rate_limit::RateLimiter;
use crate::web::{
    ApiError, bad_request, conflict, content, forbidden, not_found, safe_path, storage_path_access,
};

/// Longest drop name (= FTP username).
pub const NAME_MAX_LEN: usize = 32;
/// Length of a generated drop password.
pub const PASSWORD_LEN: usize = 24;

const PASSWORD_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Trim and lowercase a drop name and check its shape: `[a-z0-9]` first,
/// then `[a-z0-9._-]`, 1–[`NAME_MAX_LEN`] characters.
pub fn validate_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim().to_ascii_lowercase();
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c));
    if !first_ok || !rest_ok || name.len() > NAME_MAX_LEN {
        return Err(bad_request(format!(
            "Name must be 1-{NAME_MAX_LEN} characters of a-z, 0-9, '.', '_', '-', \
             starting with a letter or digit (it is the FTP username)"
        )));
    }
    Ok(name)
}

/// A folder as a normalized storage path: no leading/trailing `/`, no empty,
/// `.` or `..` segment, no control character. `""` is the storage root.
pub fn normalize_folder(raw: &str) -> Result<String, ApiError> {
    let folder = raw.trim().trim_matches('/');
    safe_path::validate(folder)?;
    if folder.split('/').any(str::is_empty) && !folder.is_empty() {
        return Err(bad_request("Folder contains an empty segment"));
    }
    if crate::storage::is_temp_name(folder) {
        return Err(bad_request("Folder is a reserved name"));
    }
    Ok(folder.to_string())
}

/// A fresh drop password; the plaintext leaves the server once, in the
/// create response (or the CLI output).
pub fn generate_password() -> Result<SecretString, ApiError> {
    let mut out = String::with_capacity(PASSWORD_LEN);
    let mut buf = zeroize::Zeroizing::new([0u8; 64]);
    while out.len() < PASSWORD_LEN {
        getrandom::fill(buf.as_mut())
            .map_err(|_| crate::web::internal("Failed to generate a password"))?;
        // Rejection sampling: 248 = 4 * 62 keeps the alphabet uniform.
        for &b in buf.iter().filter(|&&b| b < 248) {
            if out.len() == PASSWORD_LEN {
                break;
            }
            out.push(char::from(PASSWORD_ALPHABET[usize::from(b) % 62]));
        }
    }
    Ok(SecretString::from(out))
}

/// The drop's storage, when its owner (enabled) may still write to its
/// folder and the folder is a directory.
pub async fn authorize(
    db: &DatabaseConnection,
    user_id: Uuid,
    storage_id: Uuid,
    folder: &str,
) -> Result<Storage, ApiError> {
    let owner = user::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .filter(|u| u.enabled)
        .ok_or_else(|| forbidden("The drop's owner is disabled"))?;
    let model = storage_entity::Entity::find_by_id(storage_id)
        .one(db)
        .await?
        .ok_or_else(|| not_found("Storage", storage_id))?;
    storage_path_access(&Auth::new(owner), &model, folder, true, db).await?;
    let storage = Storage::open(model, db);
    match storage.stat_entry(folder).await {
        Ok(stat) if stat.is_dir() => Ok(storage),
        Ok(_) => Err(bad_request("The folder is not a directory")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(bad_request("The folder does not exist"))
        }
        Err(e) => Err(content::read_err(e)),
    }
}

/// Create a drop of `owner` on `folder` of `storage_id`; returns the row and
/// the plaintext password.
pub async fn create(
    db: &DatabaseConnection,
    owner: Uuid,
    storage_id: Uuid,
    folder: &str,
    name: &str,
) -> Result<(ftp_drop::Model, SecretString), ApiError> {
    let name = validate_name(name)?;
    let folder = normalize_folder(folder)?;
    authorize(db, owner, storage_id, &folder).await?;
    if find_by_name(db, &name).await?.is_some() {
        return Err(taken(&name));
    }
    let row_name = name.clone();
    let password = generate_password()?;
    let row = ftp_drop::ActiveModel {
        user_id: Set(owner),
        storage_id: Set(storage_id),
        folder: Set(folder),
        name: Set(name),
        password_hash: Set(Auth::hash_token(password.expose_secret())),
        created_at: Set(Utc::now()),
        last_used_at: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await
    .map_err(|e| match e.sql_err() {
        // A concurrent create with the same name won the race.
        Some(SqlErr::UniqueConstraintViolation(_)) => taken(&row_name),
        _ => e.into(),
    })?;
    Ok((row, password))
}

fn taken(name: &str) -> ApiError {
    conflict(format!("An FTP drop named '{name}' already exists"))
}

/// The drop called `name`.
pub async fn find_by_name(
    db: &DatabaseConnection,
    name: &str,
) -> Result<Option<ftp_drop::Model>, sea_orm::DbErr> {
    ftp_drop::Entity::find()
        .filter(ftp_drop::Column::Name.eq(name))
        .one(db)
        .await
}

/// What a log line may say about an attempted FTP username: the drop name
/// when a drop of that name exists, else `<unknown>` — a password typed
/// into the username field never reaches the logs.
pub async fn loggable_name(db: &DatabaseConnection, raw: &str) -> String {
    const UNKNOWN: &str = "<unknown>";
    let Ok(name) = validate_name(raw) else {
        return UNKNOWN.to_owned();
    };
    match find_by_name(db, &name).await {
        Ok(Some(_)) => name,
        _ => UNKNOWN.to_owned(),
    }
}

/// Why an FTP login was refused.
#[derive(Debug)]
pub enum LoginError {
    /// Unknown name or wrong password (recorded in the failure buckets).
    Invalid,
    /// A failure bucket of this IP or name is full (ADR 0013).
    RateLimited,
    /// A valid credential whose owner may no longer write to the folder.
    Denied(ApiError),
    Db(sea_orm::DbErr),
}

impl From<sea_orm::DbErr> for LoginError {
    fn from(e: sea_orm::DbErr) -> Self {
        Self::Db(e)
    }
}

/// Verify an FTP login. Failed credentials count toward the ADR 0013
/// buckets `ip:<addr>` and `ftp:<name>` — its own name bucket, so failures
/// against a drop named like an account never lock that account's login;
/// while either is full every login from that IP or for that name is
/// refused, a correct one included.
pub async fn login(
    db: &DatabaseConnection,
    limiter: &RateLimiter,
    name: &str,
    password: &str,
    client_ip: Option<IpAddr>,
) -> Result<ftp_drop::Model, LoginError> {
    let name = name.trim().to_ascii_lowercase();
    let buckets: Vec<String> = client_ip
        .map(|ip| format!("ip:{ip}"))
        .into_iter()
        .chain(std::iter::once(format!("ftp:{name}")))
        .collect();
    if buckets.iter().any(|b| limiter.is_limited(b)) {
        return Err(LoginError::RateLimited);
    }
    let found = ftp_drop::Entity::find()
        .filter(ftp_drop::Column::Name.eq(name.as_str()))
        .filter(ftp_drop::Column::PasswordHash.eq(Auth::hash_token(password)))
        .one(db)
        .await?;
    let Some(found) = found else {
        for b in &buckets {
            limiter.check(b);
        }
        return Err(LoginError::Invalid);
    };
    authorize(db, found.user_id, found.storage_id, &found.folder)
        .await
        .map_err(LoginError::Denied)?;
    // Bookkeeping: a failed update must not refuse a valid login.
    let touched = ftp_drop::ActiveModel {
        id: Set(found.id),
        last_used_at: Set(Some(Utc::now())),
        ..Default::default()
    }
    .update(db)
    .await;
    if let Err(err) = touched {
        tracing::warn!(ftp_drop_id = %found.id, ?err, "failed to update last_used_at");
    }
    Ok(found)
}

#[cfg(test)]
#[path = "credential_tests.rs"]
mod tests;
