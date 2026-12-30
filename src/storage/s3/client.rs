//! The S3 client of one storage (ADR 0021): `object_store`'s `AmazonS3`
//! for objects, plus the two requests it cannot express — directory marker
//! objects (a key ending in `/`; its `Path` strips the slash) and the
//! one-key connection check — signed with its own `AwsAuthorizer` and sent
//! through its own `HttpClient`. Clients are cached per storage and rebuilt
//! when the row's settings change.

use object_store::aws::{AmazonS3, AmazonS3Builder, AwsAuthorizer, AwsCredential};
use object_store::client::{
    ClientOptions, HttpClient, HttpConnector, HttpRequestBody, ReqwestConnector,
};
use object_store::path::Path as ObjectPath;
use object_store::{BackoffConfig, RetryConfig};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use secrecy::ExposeSecret;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use uuid::Uuid;

use super::settings::S3Settings;
use crate::entity::storage;

/// S3's URI encoding of a key (SigV4: everything but `A-Za-z0-9-._~`), the
/// `/` between segments kept — what `object_store` signs its own keys with.
const KEY_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'/');
/// The same for a query value (`/` encoded too).
const QUERY_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// One storage's S3 connection. No `Debug` derive: it holds the plaintext
/// secret (inside `credential`) for request signing.
pub(crate) struct Client {
    store: AmazonS3,
    http: HttpClient,
    credential: AwsCredential,
    region: String,
    /// `{endpoint}/{bucket}`: path-style addressing.
    bucket_url: String,
    /// The storage's key prefix, split into segments.
    prefix: Vec<String>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("bucket_url", &self.bucket_url)
            .field("region", &self.region)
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
    /// Build a client (no request is made). Installs `ring` as the process
    /// rustls provider first: reqwest is built without one (ADR 0021).
    pub(crate) fn new(s: &S3Settings) -> io::Result<Self> {
        // `ring` (deprecated in rustls 0.23.48 only for lacking post-quantum
        // key exchange) keeps the S3 client off aws-lc-rs (ADR 0021).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let options = ClientOptions::new()
            .with_allow_http(s.endpoint.to_ascii_lowercase().starts_with("http://"))
            .with_connect_timeout(Duration::from_secs(10))
            // No whole-request timeout: a download streams as long as the
            // reader takes; a stalled connection hits the read timeout.
            .with_timeout_disabled()
            .with_read_timeout(Duration::from_secs(60));
        let retry = RetryConfig {
            backoff: BackoffConfig::default(),
            max_retries: 3,
            retry_timeout: Duration::from_secs(30),
        };
        let store = AmazonS3Builder::new()
            .with_endpoint(&s.endpoint)
            .with_bucket_name(&s.bucket)
            .with_region(&s.region)
            .with_access_key_id(&s.access_key_id)
            .with_secret_access_key(s.secret_access_key.expose_secret())
            .with_virtual_hosted_style_request(false)
            .with_disable_tagging(true)
            .with_client_options(options.clone())
            .with_retry(retry)
            .build()
            .map_err(|e| io::Error::other(format!("S3 client: {e}")))?;
        let http = ReqwestConnector::default()
            .connect(&options.with_timeout(Duration::from_secs(15)))
            .map_err(|e| io::Error::other(format!("S3 client: {e}")))?;
        Ok(Self {
            store,
            http,
            credential: AwsCredential {
                key_id: s.access_key_id.clone(),
                secret_key: s.secret_access_key.expose_secret().to_string(),
                token: None,
            },
            region: s.region.clone(),
            bucket_url: format!("{}/{}", s.endpoint, s.bucket),
            prefix: s
                .prefix
                .split('/')
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect(),
        })
    }

    pub(crate) fn store(&self) -> &AmazonS3 {
        &self.store
    }

    /// The object key of storage path `rel` (`object_store` encodes each
    /// segment).
    pub(crate) fn path(&self, rel: &str) -> ObjectPath {
        ObjectPath::from_iter(
            self.prefix
                .iter()
                .map(String::as_str)
                .chain(rel.split('/'))
                .filter(|p| !p.is_empty()),
        )
    }

    /// Write the empty marker object `<key of dir>/`.
    pub(crate) async fn put_marker(&self, dir: &str) -> io::Result<()> {
        let url = format!("{}/{}/", self.bucket_url, encode_key(&self.path(dir)));
        self.raw(http::Method::PUT, &url).await.map(drop)
    }

    /// Delete the marker object of `dir` (absent is fine).
    pub(crate) async fn delete_marker(&self, dir: &str) -> io::Result<()> {
        let url = format!("{}/{}/", self.bucket_url, encode_key(&self.path(dir)));
        self.raw(http::Method::DELETE, &url).await.map(drop)
    }

    /// One `ListObjectsV2` with `max-keys=1` under the prefix: proves the
    /// endpoint answers, the credentials are accepted and the bucket exists.
    pub(crate) async fn check(&self) -> Result<(), CheckError> {
        let prefix = match self.prefix.is_empty() {
            true => String::new(),
            false => format!("{}/", self.path("")),
        };
        let url = format!(
            "{}?list-type=2&max-keys=1&prefix={}",
            self.bucket_url,
            utf8_percent_encode(&prefix, QUERY_ENCODE)
        );
        let response = match self.send(http::Method::GET, &url).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(endpoint = %self.bucket_url, error = %e, "S3 check: no answer");
                return Err(CheckError::Unreachable);
            }
        };
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let body = response.into_body().bytes().await.unwrap_or_default();
        let body = String::from_utf8_lossy(&body);
        tracing::warn!(endpoint = %self.bucket_url, %status, body = %body, "S3 check refused");
        Err(classify(status.as_u16(), &body))
    }

    /// Send a signed body-less request; a non-2xx answer is an error. A
    /// transport error, 429 or 5xx is retried (as `object_store` retries its
    /// own requests), so one hiccup on a marker never fails a write.
    async fn raw(&self, method: http::Method, url: &str) -> io::Result<()> {
        let mut attempt = 0;
        loop {
            let err = match self.send(method.clone(), url).await {
                Ok(response) if response.status().is_success() => return Ok(()),
                Ok(response) => {
                    let status = response.status();
                    let body = response.into_body().bytes().await.unwrap_or_default();
                    let err = io::Error::other(format!(
                        "S3 request failed: HTTP {status}: {}",
                        String::from_utf8_lossy(&body)
                    ));
                    if !retryable(status.as_u16()) {
                        return Err(err);
                    }
                    err
                }
                Err(e) => e,
            };
            match retry_delay(attempt) {
                Some(delay) => tokio::time::sleep(delay).await,
                None => return Err(err),
            }
            attempt += 1;
        }
    }

    async fn send(
        &self,
        method: http::Method,
        url: &str,
    ) -> io::Result<object_store::client::HttpResponse> {
        let mut request = http::Request::builder()
            .method(method)
            .uri(url)
            .body(HttpRequestBody::empty())
            .map_err(io::Error::other)?;
        AwsAuthorizer::new(&self.credential, "s3", &self.region)
            .try_authorize(&mut request, None)
            .map_err(|e| io::Error::other(format!("signing S3 request: {e}")))?;
        self.http.execute(request).await.map_err(io::Error::other)
    }
}

/// Whether a marker request answered `status` is worth another try.
fn retryable(status: u16) -> bool {
    status == 429 || status >= 500
}

/// The wait before retry `attempt` (from 0) of a marker request; `None`
/// once its 3 retries are spent.
fn retry_delay(attempt: u32) -> Option<Duration> {
    (attempt < 3).then(|| Duration::from_millis(200 << attempt))
}

fn encode_key(path: &ObjectPath) -> String {
    utf8_percent_encode(path.as_ref(), KEY_ENCODE).to_string()
}

/// The reason of a refused check from its status and S3 error code.
pub(crate) fn classify(status: u16, body: &str) -> CheckError {
    let code = |c: &str| body.contains(&format!("<Code>{c}</Code>"));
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

/// An `object_store` error as an I/O error (`NotFound` kept).
pub(crate) fn io_err(e: object_store::Error) -> io::Error {
    io::Error::from(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_failures_are_classified_by_status_and_code() {
        let err = |c: &str| format!("<Error><Code>{c}</Code></Error>");
        assert_eq!(
            classify(404, &err("NoSuchBucket")),
            CheckError::NoSuchBucket
        );
        assert_eq!(
            classify(403, &err("SignatureDoesNotMatch")),
            CheckError::AccessDenied
        );
        assert_eq!(
            classify(403, &err("InvalidAccessKeyId")),
            CheckError::AccessDenied
        );
        assert_eq!(
            classify(400, &err("AuthorizationHeaderMalformed")),
            CheckError::WrongRegion
        );
        assert_eq!(classify(500, ""), CheckError::Unexpected(500));
    }

    #[test]
    fn marker_requests_retry_transient_failures_three_times_with_backoff() {
        assert!(retryable(503) && retryable(500) && retryable(429));
        assert!(!retryable(403) && !retryable(404));
        let delays: Vec<_> = (0..5).map(retry_delay).collect();
        assert_eq!(
            delays,
            [
                Some(Duration::from_millis(200)),
                Some(Duration::from_millis(400)),
                Some(Duration::from_millis(800)),
                None,
                None
            ]
        );
    }

    #[test]
    fn keys_join_prefix_and_path_and_encode_like_object_store() {
        let settings = S3Settings {
            endpoint: "http://127.0.0.1:9".into(),
            bucket: "bucket".into(),
            prefix: "fam/ily".into(),
            region: "garage".into(),
            access_key_id: "k".into(),
            secret_access_key: "s".into(),
        };
        let client = Client::new(&settings).expect("client");
        assert_eq!(client.path("a/b c.jpg").as_ref(), "fam/ily/a/b c.jpg");
        assert_eq!(client.path("").as_ref(), "fam/ily");
        assert_eq!(
            encode_key(&client.path("a/b c#.jpg")),
            "fam/ily/a/b%20c%2523.jpg"
        );
        assert!(!format!("{client:?}").contains("\"s\""));
    }
}
