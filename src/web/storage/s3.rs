//! S3 settings of a storage in the admin API (ADR 0021 decision 8): the
//! request/response bodies, validation, the uniqueness of bucket + prefix
//! (checked early, then again under the bucket's lock with the write),
//! the connection check (422) and writing the settings onto a row with the
//! secret encrypted to it. The CLI (`byteburrow storage`) uses the same.

use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseTransaction, DbBackend, EntityTrait, QueryFilter, Set,
    Statement,
};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::crypto::Keys;
use crate::entity::entry;
use crate::entity::storage::{self, StorageBackend};
use crate::storage::s3::{S3Settings, check_connection, secret_aad};
use crate::web::{ApiError, bad_request, conflict, internal, unprocessable};

/// S3 connection settings in a request.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct S3SettingsRequest {
    /// `http(s)://host[:port]` of the MinIO/Garage server (path-style).
    pub endpoint: String,
    pub bucket: String,
    /// Key prefix inside the bucket (empty = the whole bucket).
    #[serde(default)]
    pub prefix: String,
    /// Defaults to `garage`.
    #[serde(default)]
    pub region: Option<String>,
    pub access_key_id: String,
    /// Write-only: required on create; on update omit it to keep the stored
    /// one. Never returned.
    #[schema(value_type = Option<String>, format = Password)]
    #[serde(default)]
    pub secret_access_key: Option<SecretString>,
}

/// S3 connection settings in a response: never the secret.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct S3SettingsResponse {
    pub endpoint: String,
    pub bucket: String,
    pub prefix: String,
    pub region: String,
    pub access_key_id: String,
}

impl S3SettingsResponse {
    /// The settings of S3 storage `model` (`None` for a local one).
    pub fn of(model: &storage::Model) -> Option<Self> {
        if model.backend != StorageBackend::S3 {
            return None;
        }
        Some(Self {
            endpoint: model.s3_endpoint.clone().unwrap_or_default(),
            bucket: model.s3_bucket.clone().unwrap_or_default(),
            prefix: model.s3_prefix.clone().unwrap_or_default(),
            region: model.s3_region.clone().unwrap_or_default(),
            access_key_id: model.s3_access_key.clone().unwrap_or_default(),
        })
    }
}

/// Validated settings from `req`; `kept` is the stored secret an update
/// keeps when the request carries none.
pub fn settings(
    req: S3SettingsRequest,
    kept: Option<SecretString>,
) -> Result<S3Settings, ApiError> {
    let secret = req
        .secret_access_key
        .or(kept)
        .ok_or_else(|| bad_request("s3.secret_access_key is required"))?;
    S3Settings {
        endpoint: req.endpoint,
        bucket: req.bucket,
        prefix: req.prefix,
        region: req.region.unwrap_or_default(),
        access_key_id: req.access_key_id,
        secret_access_key: secret,
    }
    .validated()
    .map_err(|e| bad_request(format!("Invalid S3 settings: {e}")))
}

/// The stored secret of S3 storage `model`, decrypted (an update that keeps
/// it still re-checks the connection). One that no longer decrypts — the
/// `SECRET_KEY` was rotated (ADR 0009) — is a 422 asking for it again.
pub fn stored_secret(model: &storage::Model, keys: &Keys) -> Result<SecretString, ApiError> {
    let stored = model
        .s3_secret_access_key
        .as_deref()
        .ok_or_else(|| internal(format!("S3 storage {} has no stored secret", model.id)))?;
    keys.decrypt(stored, &secret_aad(model.id)).map_err(|e| {
        tracing::warn!(storage = %model.id, error = %e, "The stored S3 secret does not decrypt");
        unprocessable(UNDECRYPTABLE_SECRET)
    })
}

/// The 422 reason of [`stored_secret`] (never names the secret).
pub const UNDECRYPTABLE_SECRET: &str = "The stored S3 secret access key cannot be decrypted \
     (was SECRET_KEY changed?); send s3.secret_access_key again";

/// 409 when another S3 storage (not `except`) uses the same bucket with an
/// overlapping prefix: ByteBurrow must be the only writer of its keys. The
/// endpoint is ignored — `http://nas:3900` and its IP name one server, and a
/// home setup has one.
pub async fn ensure_unique<C: ConnectionTrait>(
    db: &C,
    s: &S3Settings,
    except: Option<Uuid>,
) -> Result<(), ApiError> {
    let others = storage::Entity::find()
        .filter(storage::Column::Backend.eq(StorageBackend::S3))
        .filter(storage::Column::S3Bucket.eq(&s.bucket))
        .all(db)
        .await?;
    let clash = others.iter().any(|o| {
        Some(o.id) != except && overlaps(o.s3_prefix.as_deref().unwrap_or_default(), &s.prefix)
    });
    match clash {
        true => Err(conflict(format!(
            "Another storage already uses bucket '{}' with an overlapping prefix",
            s.bucket
        ))),
        false => Ok(()),
    }
}

/// [`ensure_unique`] inside `txn`, the transaction that then writes the
/// storage row, under the bucket's transaction-scoped advisory lock: two
/// concurrent creates or edits on one bucket would both pass a bare check.
pub async fn ensure_unique_locked(
    txn: &DatabaseTransaction,
    s: &S3Settings,
    except: Option<Uuid>,
) -> Result<(), ApiError> {
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 2))",
        [bucket_lock_key(&s.bucket).into()],
    ))
    .await?;
    ensure_unique(txn, s, except).await
}

/// The advisory-lock key of `bucket` (seed 2: no other lock uses it).
pub fn bucket_lock_key(bucket: &str) -> String {
    format!("s3-bucket:{bucket}")
}

/// Whether `s` names the bucket and prefix S3 storage `model` already has.
pub fn same_location(model: &storage::Model, s: &S3Settings) -> bool {
    model.s3_bucket.as_deref() == Some(s.bucket.as_str())
        && model.s3_prefix.as_deref().unwrap_or_default() == s.prefix
}

/// 409 when an edit points S3 storage `model`, which already has entries,
/// at another bucket or prefix: its rows are the tree (no scan rebuilds
/// it), so every one would name a key that is not there. Authoritative in
/// the update's transaction with the storage row locked `FOR UPDATE`
/// (writers hold `FOR KEY SHARE` on it — `storage::lock`, #133).
pub async fn ensure_location_kept<C: ConnectionTrait>(
    db: &C,
    model: &storage::Model,
    s: &S3Settings,
) -> Result<(), ApiError> {
    if same_location(model, s) {
        return Ok(());
    }
    let has_entries = entry::Entity::find()
        .filter(entry::Column::StorageId.eq(model.id))
        .one(db)
        .await?
        .is_some();
    match has_entries {
        true => Err(conflict(
            "The storage has files: its bucket and prefix cannot change",
        )),
        false => Ok(()),
    }
}

/// Whether one key prefix contains the other (`""` contains everything).
fn overlaps(a: &str, b: &str) -> bool {
    let within = |x: &str, y: &str| x.is_empty() || y == x || y.starts_with(&format!("{x}/"));
    within(a, b) || within(b, a)
}

/// 422 with a fixed reason unless the settings reach their bucket.
pub async fn check(s: &S3Settings) -> Result<(), ApiError> {
    check_connection(s)
        .await
        .map_err(|e| unprocessable(format!("S3 connection check failed: {e}")))
}

/// Write `s` onto the row `id` of `active`, the secret encrypted to it.
pub fn apply(
    active: &mut storage::ActiveModel,
    id: Uuid,
    s: &S3Settings,
    keys: &Keys,
) -> Result<(), ApiError> {
    let secret = s
        .encrypted_secret(keys, id)
        .map_err(|e| internal(format!("encrypting the S3 secret: {e}")))?;
    active.backend = Set(StorageBackend::S3);
    active.path = Set(String::new());
    active.s3_endpoint = Set(Some(s.endpoint.clone()));
    active.s3_bucket = Set(Some(s.bucket.clone()));
    active.s3_prefix = Set(Some(s.prefix.clone()));
    active.s3_region = Set(Some(s.region.clone()));
    active.s3_access_key = Set(Some(s.access_key_id.clone()));
    active.s3_secret_access_key = Set(Some(secret));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_overlap_by_whole_segments() {
        assert!(overlaps("", "x"));
        assert!(overlaps("a", "a"));
        assert!(overlaps("a", "a/b"));
        assert!(overlaps("a/b", "a"));
        assert!(!overlaps("a", "ab"));
        assert!(!overlaps("a/b", "a/c"));
    }

    #[test]
    fn a_missing_secret_is_refused_and_a_kept_one_used() {
        let req = || S3SettingsRequest {
            endpoint: "http://nas:3900".into(),
            bucket: "photos".into(),
            prefix: String::new(),
            region: None,
            access_key_id: "GK1".into(),
            secret_access_key: None,
        };
        assert!(settings(req(), None).is_err());
        let s = settings(req(), Some(SecretString::from("kept"))).expect("kept secret");
        assert_eq!(s.region, crate::storage::s3::DEFAULT_REGION);
    }
}
