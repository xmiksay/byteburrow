//! The connection settings of an S3 storage (ADR 0021): validated input
//! from the API/CLI, and the decrypted form read back from a `storage` row.

use secrecy::{ExposeSecret, SecretString};
use std::io;
use uuid::Uuid;

use crate::crypto::{Keys, column_aad};
use crate::entity::storage;

/// Region when none is given: Garage's default (`s3_region = "garage"`);
/// MinIO accepts any region unless one is configured.
pub const DEFAULT_REGION: &str = "garage";

/// The column the secret access key is stored in (and bound to, ADR 0009).
const SECRET_COLUMN: &str = "s3_secret_access_key";

/// Endpoint, bucket, prefix, region and credentials of one S3 storage. The
/// secret stays a [`SecretString`] (its `Debug` is redacted); no `Serialize`.
#[derive(Debug, Clone)]
pub struct S3Settings {
    /// `http(s)://host[:port][/path]`, no trailing `/`.
    pub endpoint: String,
    pub bucket: String,
    /// Key prefix without leading/trailing `/`; empty = the whole bucket.
    pub prefix: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: SecretString,
}

impl S3Settings {
    /// Normalize and validate user input; the error names the field (never
    /// a secret value).
    pub fn validated(mut self) -> Result<Self, String> {
        self.endpoint = self.endpoint.trim().trim_end_matches('/').to_string();
        let lower = self.endpoint.to_ascii_lowercase();
        let rest = lower
            .strip_prefix("http://")
            .or_else(|| lower.strip_prefix("https://"))
            .ok_or("endpoint must be an http:// or https:// URL")?;
        let parsed = reqwest::Url::parse(&self.endpoint).map_err(|_| "endpoint is not a URL")?;
        if rest.is_empty()
            || parsed.host_str().is_none_or(str::is_empty)
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
        {
            return Err("endpoint must be a plain http(s)://host[:port] URL".into());
        }
        self.bucket = self.bucket.trim().to_string();
        let bucket_ok = (3..=63).contains(&self.bucket.len())
            && self
                .bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
        if !bucket_ok {
            return Err("bucket must be 3–63 characters of a-z, 0-9, '.' and '-'".into());
        }
        self.prefix = self.prefix.trim().trim_matches('/').to_string();
        if self
            .prefix
            .split('/')
            .any(|s| (s.is_empty() && !self.prefix.is_empty()) || s == "." || s == "..")
            || self.prefix.chars().any(char::is_control)
        {
            return Err(
                "prefix must be '/'-separated names without '.', '..' or empty parts".into(),
            );
        }
        self.region = self.region.trim().to_string();
        if self.region.is_empty() {
            self.region = DEFAULT_REGION.to_string();
        }
        if !self
            .region
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("region must be letters, digits, '-' and '_'".into());
        }
        self.access_key_id = self.access_key_id.trim().to_string();
        if self.access_key_id.is_empty() || self.access_key_id.chars().any(char::is_control) {
            return Err("access key id is required".into());
        }
        let secret = self.secret_access_key.expose_secret();
        if secret.is_empty() || secret.chars().any(char::is_control) {
            return Err("secret access key is required".into());
        }
        Ok(self)
    }

    /// The settings stored on S3 storage `model`, the secret decrypted with
    /// its row-bound associated data.
    pub fn from_model(model: &storage::Model, keys: &Keys) -> io::Result<Self> {
        let field = |v: &Option<String>, name: &str| {
            v.clone()
                .ok_or_else(|| io::Error::other(format!("S3 storage {} has no {name}", model.id)))
        };
        let stored = field(&model.s3_secret_access_key, "secret access key")?;
        let secret = keys
            .decrypt(&stored, &secret_aad(model.id))
            .map_err(|e| io::Error::other(format!("S3 storage {}: {e}", model.id)))?;
        Ok(Self {
            endpoint: field(&model.s3_endpoint, "endpoint")?,
            bucket: field(&model.s3_bucket, "bucket")?,
            prefix: model.s3_prefix.clone().unwrap_or_default(),
            region: field(&model.s3_region, "region")?,
            access_key_id: field(&model.s3_access_key, "access key id")?,
            secret_access_key: secret,
        })
    }

    /// The stored (encrypted) secret for storage row `id`.
    pub fn encrypted_secret(&self, keys: &Keys, id: Uuid) -> anyhow::Result<String> {
        keys.encrypt(&self.secret_access_key, &secret_aad(id))
    }
}

/// Associated data of `storage.s3_secret_access_key` of row `id`.
pub fn secret_aad(id: Uuid) -> Vec<u8> {
    column_aad("storage", SECRET_COLUMN, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> S3Settings {
        S3Settings {
            endpoint: " http://nas.lan:3900/ ".into(),
            bucket: "photos".into(),
            prefix: "/family/2026/".into(),
            region: String::new(),
            access_key_id: "GK1234".into(),
            secret_access_key: SecretString::from("very-secret-key"),
        }
    }

    #[test]
    fn validation_normalizes_endpoint_prefix_and_region() {
        let s = settings().validated().expect("valid");
        assert_eq!(s.endpoint, "http://nas.lan:3900");
        assert_eq!(s.prefix, "family/2026");
        assert_eq!(s.region, DEFAULT_REGION);
    }

    #[test]
    fn validation_rejects_bad_fields_without_echoing_the_secret() {
        let cases: [fn(&mut S3Settings); 7] = [
            |s| s.endpoint = "ftp://nas".into(),
            |s| s.endpoint = "http://user:pw@nas".into(),
            |s| s.endpoint = "http://nas/?x=1".into(),
            |s| s.bucket = "No_Caps".into(),
            |s| s.prefix = "a/../b".into(),
            |s| s.access_key_id = " ".into(),
            |s| s.secret_access_key = SecretString::from(""),
        ];
        for case in cases {
            let mut s = settings();
            case(&mut s);
            let err = s.validated().expect_err("invalid");
            assert!(!err.contains("very-secret-key"), "{err}");
        }
    }

    #[test]
    fn debug_never_prints_the_secret() {
        let out = format!("{:?}", settings());
        assert!(!out.contains("very-secret-key"), "{out}");
    }

    #[test]
    fn stored_secret_round_trips_only_on_its_own_row() {
        let keys = Keys::from_master(&[7; 32]);
        let id = Uuid::from_u128(5);
        let s = settings().validated().expect("valid");
        let model = storage::Model {
            id,
            backend: storage::StorageBackend::S3,
            s3_endpoint: Some(s.endpoint.clone()),
            s3_bucket: Some(s.bucket.clone()),
            s3_prefix: Some(s.prefix.clone()),
            s3_region: Some(s.region.clone()),
            s3_access_key: Some(s.access_key_id.clone()),
            s3_secret_access_key: Some(s.encrypted_secret(&keys, id).expect("encrypt")),
            ..Default::default()
        };
        let back = S3Settings::from_model(&model, &keys).expect("decrypt");
        assert_eq!(back.secret_access_key.expose_secret(), "very-secret-key");
        let moved = storage::Model {
            id: Uuid::from_u128(6),
            ..model
        };
        let err = S3Settings::from_model(&moved, &keys).expect_err("bound to row 5");
        assert!(!err.to_string().contains("very-secret-key"));
    }
}
