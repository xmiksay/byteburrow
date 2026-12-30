//! One S3 request before signing, its payload hash and how long its
//! answer may take.

use bytes::Bytes;
use http::Method;
use std::time::Duration;

use crate::{Error, Result, sigv4};

pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// The slowest uplink a request body is given time for.
const MIN_UPLOAD_BYTES_PER_SEC: u64 = 16 * 1024;
/// The slowest server-side copy (`CopyObject`, `UploadPartCopy`) waited for.
const MIN_COPY_BYTES_PER_SEC: u64 = 16 * 1024 * 1024;
/// A payload from this size on is hashed on the blocking pool, not inline
/// on the async task (a part is 5 MiB or more).
const BLOCKING_HASH: usize = 1024 * 1024;

/// One S3 request before signing.
pub(super) struct Call<'a> {
    pub method: Method,
    /// `None`: a bucket-level request.
    pub key: Option<&'a str>,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(&'static str, String)>,
    pub body: Bytes,
    /// Bytes the server copies before it answers.
    pub copied: u64,
}

impl<'a> Call<'a> {
    pub fn new(method: Method, key: Option<&'a str>) -> Self {
        Self {
            method,
            key,
            query: Vec::new(),
            headers: Vec::new(),
            body: Bytes::new(),
            copied: 0,
        }
    }

    pub fn query(mut self, key: &str, value: impl Into<String>) -> Self {
        self.query.push((key.to_string(), value.into()));
        self
    }

    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    pub fn body(mut self, body: Bytes) -> Self {
        self.body = body;
        self
    }

    /// The server copies `bytes` before answering (a server-side copy).
    pub fn copying(mut self, bytes: u64) -> Self {
        self.copied = bytes;
        self
    }

    /// How long the answer's head may take.
    pub fn head_timeout(&self) -> Duration {
        head_timeout(self.body.len() as u64, self.copied)
    }
}

/// How long the answer's head may take after sending `sent` bytes for a
/// request that has the server copy `copied` bytes.
pub(super) fn head_timeout(sent: u64, copied: u64) -> Duration {
    READ_TIMEOUT
        + Duration::from_secs(sent / MIN_UPLOAD_BYTES_PER_SEC)
        + Duration::from_secs(copied / MIN_COPY_BYTES_PER_SEC)
}

/// The hex SHA-256 of a request body, computed once per call (not per
/// attempt); a large one on the blocking pool.
pub(super) async fn payload_hash(body: &Bytes) -> Result<String> {
    if body.len() < BLOCKING_HASH {
        return Ok(sigv4::hex_sha256(body));
    }
    let body = body.clone();
    tokio::task::spawn_blocking(move || sigv4::hex_sha256(&body))
        .await
        .map_err(|e| Error::transport(format!("hashing the S3 payload: {e}")))
}
