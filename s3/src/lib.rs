//! ByteBurrow's own S3 client (#131, ADR 0021 amendment 2026-12-30): the
//! [`S3Client`] trait — exactly the operations ByteBurrow uses —, an HTTP
//! implementation ([`HttpS3`]: hyper + rustls, path-style addressing,
//! SigV4) and an in-memory one ([`memory::MemoryS3`], feature `memory`).
//! One contract suite (`contract_tests.rs`) runs against both, the HTTP
//! client talking to an in-process `s3s-fs` server. [`sigv4`] and [`xml`]
//! are kept free of client state so the S3 API export (#98) can verify
//! requests and write answers with the same code.
//!
//! Keys are plain strings, sent exactly: every byte but `A-Za-z0-9-._~` and
//! `/` is percent-encoded once, a trailing `/` (a directory marker) kept.

mod error;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
mod http;
#[cfg(any(test, feature = "memory"))]
pub mod memory;
mod ops;
pub mod sigv4;
pub mod xml;

#[cfg(test)]
mod contract_tests;
#[cfg(test)]
mod sigv4_tests;

pub use error::{Error, Result};
pub use http::{HttpConfig, HttpS3};
pub use ops::{MAX_COPY_OBJECT, collect, copy, copy_sized, delete_many, list_all, list_dirs};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream::BoxStream;
use std::ops::Range;
use std::time::SystemTime;

/// An object's bytes as they arrive.
pub type ByteStream = BoxStream<'static, Result<Bytes>>;

/// One object of a listing or a `HEAD`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMeta {
    pub key: String,
    pub size: u64,
    pub last_modified: SystemTime,
}

/// The answer of a `GET`: the whole object's size (not the range's) and
/// its bytes.
pub struct GetObject {
    pub size: u64,
    pub last_modified: SystemTime,
    pub body: ByteStream,
}

/// One page of a `ListObjectsV2`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListPage {
    pub objects: Vec<ObjectMeta>,
    /// With a delimiter: the "directories" (each ending in the delimiter).
    pub common_prefixes: Vec<String>,
    /// Where the next page starts; `None` on the last one.
    pub next_token: Option<String>,
}

/// A `ListObjectsV2` request.
#[derive(Debug, Clone, Default)]
pub struct ListRequest<'a> {
    pub prefix: &'a str,
    pub delimiter: Option<&'a str>,
    pub continuation_token: Option<&'a str>,
    /// At most this many keys and prefixes (S3's default: 1000).
    pub max_keys: Option<u32>,
}

/// A part of a multipart upload, as `CompleteMultipartUpload` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedPart {
    pub number: u32,
    pub etag: String,
    /// The part's length (not sent): a completion whose answer was lost
    /// takes the object at its key as its own only when it is the parts'
    /// total size.
    pub size: u64,
}

/// The S3 operations ByteBurrow uses, on one bucket. Errors with status
/// 404 mean the key, upload or bucket does not exist ([`Error::is_not_found`]);
/// 412 a failed `If-None-Match: *` ([`Error::is_precondition_failed`]).
#[async_trait]
pub trait S3Client: Send + Sync {
    /// `HeadBucket`: the bucket exists and the credentials reach it.
    async fn head_bucket(&self) -> Result<()>;

    /// `PutObject`; with `if_none_match`, only when no object is at `key`
    /// (`If-None-Match: *`).
    async fn put_object(&self, key: &str, body: Bytes, if_none_match: bool) -> Result<()>;

    /// `GetObject`, of `range` only when given (not empty, inside the
    /// object).
    async fn get_object(&self, key: &str, range: Option<Range<u64>>) -> Result<GetObject>;

    /// `HeadObject`.
    async fn head_object(&self, key: &str) -> Result<ObjectMeta>;

    /// `DeleteObject`; an absent key is fine.
    async fn delete_object(&self, key: &str) -> Result<()>;

    /// `DeleteObjects` of at most 1000 keys; absent keys are fine.
    async fn delete_objects(&self, keys: &[String]) -> Result<()>;

    /// `CopyObject` (server side, at most [`MAX_COPY_OBJECT`] bytes — use
    /// [`copy`] for any size) of `from`, of `size` bytes (it sizes the wait
    /// for the answer).
    async fn copy_object(&self, from: &str, to: &str, size: u64) -> Result<()>;

    /// `CreateMultipartUpload`; returns the upload id.
    async fn create_multipart(&self, key: &str) -> Result<String>;

    /// `UploadPart` (`number` 1..=10000); returns the part's ETag.
    async fn upload_part(
        &self,
        key: &str,
        upload_id: &str,
        number: u32,
        body: Bytes,
    ) -> Result<String>;

    /// `UploadPartCopy` of `range` of object `from`; returns the ETag.
    async fn upload_part_copy(
        &self,
        key: &str,
        upload_id: &str,
        number: u32,
        from: &str,
        range: Range<u64>,
    ) -> Result<String>;

    /// `CompleteMultipartUpload`; with `if_none_match`, only when no object
    /// is at `key`. A retry after a lost answer that finds the upload gone
    /// (`NoSuchUpload`) succeeds when an object of the parts' total size is
    /// at `key`.
    async fn complete_multipart(
        &self,
        key: &str,
        upload_id: &str,
        parts: &[CompletedPart],
        if_none_match: bool,
    ) -> Result<()>;

    /// `AbortMultipartUpload`.
    async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<()>;

    /// One page of `ListObjectsV2`.
    async fn list_objects_v2(&self, request: ListRequest<'_>) -> Result<ListPage>;
}
