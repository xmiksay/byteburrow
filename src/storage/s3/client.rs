//! The S3 client of one storage (ADR 0021, #131): a [`byteburrow_s3`]
//! client for the storage's bucket plus its key prefix. Keys are the
//! storage paths under the prefix, exact — a directory marker is the key
//! of the directory with a trailing `/`. Clients are cached per storage and
//! rebuilt when the row's settings change.

use byteburrow_s3::{HttpConfig, HttpS3, ListRequest, S3Client};
use bytes::Bytes;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io;
use std::sync::{Arc, LazyLock, Mutex};
use uuid::Uuid;

use super::settings::S3Settings;
use crate::entity::storage;

/// One storage's S3 connection. No `Debug` derive: the client holds the
/// secret for request signing.
pub(crate) struct Client {
    s3: Arc<dyn S3Client>,
    /// Where the bucket is, for logs.
    location: String,
    /// The storage's key prefix (no leading/trailing `/`; empty = the
    /// whole bucket).
    prefix: String,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("location", &self.location)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

/// Why a connection check failed: fixed reasons for the 422 (the
/// provider's raw answer is logged, never returned).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckError {
    Unreachable,
    AccessDenied,
    NoSuchBucket,
    WrongRegion,
    Unexpected(u16),
}

impl std::fmt::Display for CheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable => f.write_str("the S3 endpoint is unreachable"),
            Self::AccessDenied => {
                f.write_str("the S3 server refused the access key id / secret access key")
            }
            Self::NoSuchBucket => f.write_str("the bucket does not exist"),
            Self::WrongRegion => f.write_str("the region does not match the S3 server's"),
            Self::Unexpected(status) => {
                write!(f, "the S3 server answered the check with HTTP {status}")
            }
        }
    }
}

impl Client {
    /// Build a client (no request is made).
    pub(crate) fn new(s: &S3Settings) -> io::Result<Self> {
        let http = HttpS3::new(&HttpConfig {
            endpoint: s.endpoint.clone(),
            bucket: s.bucket.clone(),
            region: s.region.clone(),
            access_key_id: s.access_key_id.clone(),
            secret_access_key: s.secret_access_key.clone(),
        })?;
        Ok(Self::with(
            Arc::new(http),
            format!("{}/{}", s.endpoint, s.bucket),
            &s.prefix,
        ))
    }

    /// A client over any [`S3Client`] (the in-memory one in tests).
    pub(crate) fn with(s3: Arc<dyn S3Client>, location: String, prefix: &str) -> Self {
        let prefix = prefix
            .split('/')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("/");
        Self {
            s3,
            location,
            prefix,
        }
    }

    pub(crate) fn s3(&self) -> &dyn S3Client {
        self.s3.as_ref()
    }

    /// The S3 client, for a task that outlives the borrow.
    pub(crate) fn shared(&self) -> Arc<dyn S3Client> {
        self.s3.clone()
    }

    /// The object key of storage path `rel` (empty segments dropped).
    pub(crate) fn key(&self, rel: &str) -> String {
        self.prefix
            .split('/')
            .chain(rel.split('/'))
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The listing prefix of everything below directory `rel`: its key and
    /// `/`, or `""` for the root of a storage without prefix.
    pub(crate) fn dir_prefix(&self, rel: &str) -> String {
        match self.key(rel) {
            key if key.is_empty() => key,
            key => format!("{key}/"),
        }
    }

    /// Write the empty marker object `<key of dir>/`.
    pub(crate) async fn put_marker(&self, dir: &str) -> io::Result<()> {
        let key = self.dir_prefix(dir);
        Ok(self.s3.put_object(&key, Bytes::new(), false).await?)
    }

    /// Delete the marker object of `dir` (absent is fine).
    pub(crate) async fn delete_marker(&self, dir: &str) -> io::Result<()> {
        Ok(self.s3.delete_object(&self.dir_prefix(dir)).await?)
    }

    /// One `ListObjectsV2` with `max-keys=1` under the prefix: proves the
    /// endpoint answers, the credentials are accepted and the bucket exists.
    pub(crate) async fn check(&self) -> Result<(), CheckError> {
        let prefix = self.dir_prefix("");
        let request = ListRequest {
            prefix: &prefix,
            max_keys: Some(1),
            ..Default::default()
        };
        match self.s3.list_objects_v2(request).await {
            Ok(_) => Ok(()),
            Err(byteburrow_s3::Error::Transport(e)) => {
                tracing::warn!(endpoint = %self.location, error = %e, "S3 check: no answer");
                Err(CheckError::Unreachable)
            }
            Err(e) => {
                tracing::warn!(endpoint = %self.location, error = %e, "S3 check refused");
                Err(classify(e.status().unwrap_or(0), e.code()))
            }
        }
    }
}

/// The reason of a refused check from its status and S3 error code.
pub(crate) fn classify(status: u16, code: &str) -> CheckError {
    let code = |c: &str| code == c;
    if code("AuthorizationHeaderMalformed") || code("InvalidRegion") {
        return CheckError::WrongRegion;
    }
    match status {
        404 => CheckError::NoSuchBucket,
        401 | 403 => CheckError::AccessDenied,
        _ if code("NoSuchBucket") => CheckError::NoSuchBucket,
        _ if code("InvalidAccessKeyId") || code("SignatureDoesNotMatch") => {
            CheckError::AccessDenied
        }
        other => CheckError::Unexpected(other),
    }
}

/// Clients by storage id, with the [`fingerprint`] they were built from.
type Cache = HashMap<Uuid, (u64, Arc<Client>)>;

static CLIENTS: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

fn clients() -> std::sync::MutexGuard<'static, Cache> {
    CLIENTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Drop the cached client of a deleted storage.
pub fn forget_client(storage_id: Uuid) {
    clients().remove(&storage_id);
}

/// A storage's client from the cache, (re)built when its settings changed.
pub(crate) fn client_for(model: &storage::Model) -> io::Result<Arc<Client>> {
    let fingerprint = fingerprint(model);
    let mut cache = clients();
    if let Some((fp, client)) = cache.get(&model.id)
        && *fp == fingerprint
    {
        return Ok(client.clone());
    }
    let config = crate::config::Config::try_get()
        .ok_or_else(|| io::Error::other("S3 storage needs the configuration (SECRET_KEY)"))?;
    let settings = S3Settings::from_model(model, &config.secret_key)?;
    let client = Arc::new(Client::new(&settings)?);
    cache.insert(model.id, (fingerprint, client.clone()));
    Ok(client)
}

/// Changes whenever a connection setting (or the stored ciphertext) does.
fn fingerprint(m: &storage::Model) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (
        &m.s3_endpoint,
        &m.s3_bucket,
        &m.s3_prefix,
        &m.s3_region,
        &m.s3_access_key,
        &m.s3_secret_access_key,
    )
        .hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_failures_are_classified_by_status_and_code() {
        assert_eq!(classify(404, "NoSuchBucket"), CheckError::NoSuchBucket);
        assert_eq!(
            classify(403, "SignatureDoesNotMatch"),
            CheckError::AccessDenied
        );
        assert_eq!(
            classify(403, "InvalidAccessKeyId"),
            CheckError::AccessDenied
        );
        assert_eq!(
            classify(400, "AuthorizationHeaderMalformed"),
            CheckError::WrongRegion
        );
        assert_eq!(classify(400, "NoSuchBucket"), CheckError::NoSuchBucket);
        assert_eq!(classify(500, ""), CheckError::Unexpected(500));
    }

    #[test]
    fn keys_join_prefix_and_path_exactly() {
        let settings = S3Settings {
            endpoint: "http://127.0.0.1:9".into(),
            bucket: "bucket".into(),
            prefix: "fam/ily".into(),
            region: "garage".into(),
            access_key_id: "k".into(),
            secret_access_key: "s".into(),
        };
        let client = Client::new(&settings).expect("client");
        assert_eq!(client.key("a/b c#%.jpg"), "fam/ily/a/b c#%.jpg");
        assert_eq!(client.key(""), "fam/ily");
        assert_eq!(client.dir_prefix("a"), "fam/ily/a/");
        assert_eq!(client.dir_prefix(""), "fam/ily/");
        assert!(!format!("{client:?}").contains("\"s\""));
        let bare = Client::with(
            Arc::new(byteburrow_s3::memory::MemoryS3::new()),
            "mem".into(),
            "",
        );
        assert_eq!(bare.key("x/y"), "x/y");
        assert_eq!(bare.dir_prefix(""), "");
        assert_eq!(bare.dir_prefix("x"), "x/");
    }
}
