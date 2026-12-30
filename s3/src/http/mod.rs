//! The HTTP implementation of [`crate::S3Client`]: hyper-util's pooled
//! client over rustls (`ring`, the provider core uses), path-style
//! addressing (`{endpoint}/{bucket}/{key}`, what MinIO and Garage serve),
//! every request signed with SigV4 and its payload hashed. Request bodies
//! are in memory (an upload is sent part by part, each part buffered);
//! response bodies stream.
//!
//! Timeouts: 10 s to connect; the answer's head within 60 s plus 1 s per
//! 16 KiB sent (a slow uplink still gets a large part through); 60 s
//! between two chunks of an answer's body. A transport error, 429, 5xx
//! (but 501) or `<Error>` in a 200 answer is retried three times (200, 400, 800 ms
//! apart) — every body is in memory, so every request can be replayed. A
//! replayed request may meet its own earlier effect when only the answer
//! was lost: a conditional `PUT` its own object (412, which the caller
//! handles), a `CompleteMultipartUpload` a finished upload (404
//! `NoSuchUpload`, taken as success when the object is there; a conditional
//! one may answer 412 first, which core's caller handles the same way).

mod ops;
mod tls;

use bytes::Bytes;
use chrono::Utc;
use futures_util::StreamExt;
use http::{Method, Request, Response};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use secrecy::{ExposeSecret, SecretString};
use std::time::{Duration, SystemTime};

use crate::sigv4::{self, Credentials, uri_encode};
use crate::{ByteStream, Error, Result, xml};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// The slowest uplink a request body is given time for.
const MIN_UPLOAD_BYTES_PER_SEC: u64 = 16 * 1024;
const RETRIES: u32 = 3;

/// Where and as whom one bucket is reached. No `Serialize`; `Debug`
/// redacts the secret.
#[derive(Clone)]
pub struct HttpConfig {
    /// `http(s)://host[:port][/path]`.
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: SecretString,
}

impl std::fmt::Debug for HttpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpConfig")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("access_key_id", &self.access_key_id)
            .finish_non_exhaustive()
    }
}

type HttpsClient = Client<hyper_rustls::HttpsConnector<HttpConnector>, Full<Bytes>>;

/// An S3 bucket over HTTP(S). No `Debug` derive: it holds the secret.
pub struct HttpS3 {
    client: HttpsClient,
    /// `scheme://authority`.
    origin: String,
    /// The `Host` header: the endpoint's authority.
    host: String,
    bucket: String,
    /// `{endpoint path}/{bucket}`, encoded.
    bucket_path: String,
    region: String,
    access_key_id: String,
    secret: SecretString,
}

impl std::fmt::Debug for HttpS3 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpS3")
            .field("origin", &self.origin)
            .field("bucket_path", &self.bucket_path)
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

/// One S3 request before signing.
struct Call<'a> {
    method: Method,
    /// `None`: a bucket-level request.
    key: Option<&'a str>,
    query: Vec<(String, String)>,
    headers: Vec<(&'static str, String)>,
    body: Bytes,
}

impl<'a> Call<'a> {
    fn new(method: Method, key: Option<&'a str>) -> Self {
        Self {
            method,
            key,
            query: Vec::new(),
            headers: Vec::new(),
            body: Bytes::new(),
        }
    }

    fn query(mut self, key: &str, value: impl Into<String>) -> Self {
        self.query.push((key.to_string(), value.into()));
        self
    }

    fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    fn body(mut self, body: Bytes) -> Self {
        self.body = body;
        self
    }
}

impl HttpS3 {
    /// A client for `config` (no request is made).
    pub fn new(config: &HttpConfig) -> Result<Self> {
        let uri: http::Uri = config
            .endpoint
            .parse()
            .map_err(|e| Error::transport(format!("S3 endpoint: {e}")))?;
        let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
            return Err(Error::transport(
                "S3 endpoint must be http(s)://host[:port]",
            ));
        };
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(CONNECT_TIMEOUT));
        http.set_keepalive(Some(Duration::from_secs(30)));
        http.set_nodelay(true);
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls::config()?)
            .https_or_http()
            .enable_http1()
            .wrap_connector(http);
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(20))
            .pool_timer(TokioTimer::new())
            .build(https);
        let base = uri.path().trim_end_matches('/');
        Ok(Self {
            client,
            origin: format!("{scheme}://{authority}"),
            host: authority.to_string(),
            bucket: config.bucket.clone(),
            bucket_path: format!("{base}/{}", uri_encode(&config.bucket, false)),
            region: config.region.clone(),
            access_key_id: config.access_key_id.clone(),
            secret: config.secret_access_key.clone(),
        })
    }

    fn path(&self, key: Option<&str>) -> String {
        match key {
            Some(key) => format!("{}/{}", self.bucket_path, uri_encode(key, true)),
            None => self.bucket_path.clone(),
        }
    }

    /// The value of `x-amz-copy-source` for `key` of this bucket.
    fn copy_source(&self, key: &str) -> String {
        format!(
            "/{}/{}",
            uri_encode(&self.bucket, false),
            uri_encode(key, true)
        )
    }

    fn request(&self, call: &Call<'_>) -> Result<Request<Full<Bytes>>> {
        let now = Utc::now();
        let path = self.path(call.key);
        let query = sigv4::canonical_query(&call.query);
        let payload = sigv4::hex_sha256(&call.body);
        let mut headers: Vec<(String, String)> = vec![
            ("host".into(), self.host.clone()),
            ("x-amz-content-sha256".into(), payload.clone()),
            ("x-amz-date".into(), sigv4::amz_date(now)),
        ];
        headers.extend(call.headers.iter().map(|(n, v)| (n.to_string(), v.clone())));
        let signed = sigv4::Request {
            method: call.method.as_str(),
            canonical_uri: &path,
            query: &call.query,
            headers: &headers,
            payload_hash: &payload,
        };
        let creds = Credentials {
            access_key_id: &self.access_key_id,
            secret_access_key: self.secret.expose_secret(),
            region: &self.region,
            service: "s3",
        };
        let authorization = sigv4::authorization(&signed, &creds, now);
        let uri = match query.is_empty() {
            true => format!("{}{path}", self.origin),
            false => format!("{}{path}?{query}", self.origin),
        };
        let mut builder = Request::builder().method(call.method.clone()).uri(uri);
        for (name, value) in &headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        builder
            .header("authorization", authorization)
            .body(Full::new(call.body.clone()))
            .map_err(Error::transport)
    }

    /// Send `call` (retried as the module says); a non-2xx answer is an
    /// [`Error::Service`].
    async fn send(&self, call: Call<'_>) -> Result<Response<Incoming>> {
        retrying(|| self.attempt(&call)).await.0
    }

    async fn attempt(&self, call: &Call<'_>) -> Result<Response<Incoming>> {
        let request = self.request(call)?;
        let wait = head_timeout(call.body.len() as u64);
        let response = tokio::time::timeout(wait, self.client.request(request))
            .await
            .map_err(|_| Error::transport("timed out waiting for the S3 answer"))?
            .map_err(Error::transport)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = read_body(response).await.unwrap_or_default();
        Err(service_error(status, &body))
    }

    /// [`Self::send`], the (small) answer body read whole; an `<Error>` in
    /// a 200 answer is an error, retried like a 5xx.
    async fn send_read(&self, call: Call<'_>) -> Result<(http::HeaderMap, Bytes)> {
        self.send_read_retried(call).await.0
    }

    /// [`Self::send_read`], and whether the request was sent more than once.
    async fn send_read_retried(&self, call: Call<'_>) -> (Result<(http::HeaderMap, Bytes)>, bool) {
        retrying(|| async {
            let response = self.attempt(&call).await?;
            let headers = response.headers().clone();
            let body = read_body(response).await?;
            error_in_ok(&body)?;
            Ok((headers, body))
        })
        .await
    }
}

/// Run `attempt` until it succeeds, fails for good or the retries are
/// spent; the result and whether it ran more than once.
async fn retrying<T, F, Fut>(mut attempt: F) -> (Result<T>, bool)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let mut tries = 0;
    loop {
        let err = match attempt().await {
            Ok(value) => return (Ok(value), tries > 0),
            Err(e) => e,
        };
        match retry_delay(tries).filter(|_| err.is_retryable()) {
            Some(delay) => tokio::time::sleep(delay).await,
            None => return (Err(err), tries > 0),
        }
        tries += 1;
    }
}

/// The error of a non-2xx answer: the S3 code and message from its XML
/// body, or the status text when there is none (a `HEAD`).
fn service_error(status: http::StatusCode, body: &[u8]) -> Error {
    match xml::from_slice::<xml::ErrorBody>(body) {
        Ok(e) if !e.code.is_empty() => Error::service(status.as_u16(), &e.code, e.message),
        _ => Error::service(
            status.as_u16(),
            status.canonical_reason().unwrap_or(""),
            String::from_utf8_lossy(body).into_owned(),
        ),
    }
}

/// An error S3 sends with status 200 (in the body of `CopyObject`,
/// `UploadPartCopy`, `CompleteMultipartUpload`).
fn error_in_ok(body: &[u8]) -> Result<()> {
    match xml::root_name(body) {
        Some("Error") => Err(service_error(http::StatusCode::INTERNAL_SERVER_ERROR, body)),
        _ => Ok(()),
    }
}

/// How long the answer's head may take after sending `body_len` bytes.
fn head_timeout(body_len: u64) -> Duration {
    READ_TIMEOUT + Duration::from_secs(body_len / MIN_UPLOAD_BYTES_PER_SEC)
}

/// The wait before retry `attempt` (from 0); `None` once they are spent.
fn retry_delay(attempt: u32) -> Option<Duration> {
    (attempt < RETRIES).then(|| Duration::from_millis(200 << attempt))
}

async fn read_body(response: Response<Incoming>) -> Result<Bytes> {
    collect_body(response.into_body(), READ_TIMEOUT).await
}

/// The whole of `body`; a pause over `wait` between two chunks fails it (a
/// long copy's answer trickles in as keep-alive whitespace).
async fn collect_body<B>(mut body: B, wait: Duration) -> Result<Bytes>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: std::fmt::Display,
{
    let mut out = bytes::BytesMut::new();
    while let Some(chunk) = next_chunk(&mut body, wait).await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out.freeze())
}

/// The body as a stream; a pause over [`READ_TIMEOUT`] fails it.
fn stream(body: Incoming) -> ByteStream {
    futures_util::stream::unfold(Some(body), |state| async move {
        let mut body = state?;
        match next_chunk(&mut body, READ_TIMEOUT).await? {
            Ok(data) => Some((Ok(data), Some(body))),
            Err(e) => Some((Err(e), None)),
        }
    })
    .boxed()
}

/// The next non-empty data chunk of `body` (`None` at its end); a pause
/// over `wait` is an error.
async fn next_chunk<B>(body: &mut B, wait: Duration) -> Option<Result<Bytes>>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: std::fmt::Display,
{
    loop {
        match tokio::time::timeout(wait, body.frame()).await {
            Err(_) => return Some(Err(Error::transport("timed out reading the S3 answer"))),
            Ok(None) => return None,
            Ok(Some(Err(e))) => return Some(Err(Error::transport(e))),
            Ok(Some(Ok(frame))) => match frame.into_data() {
                Ok(data) if !data.is_empty() => return Some(Ok(data)),
                _ => continue,
            },
        }
    }
}

fn header<'h>(headers: &'h http::HeaderMap, name: &str) -> Result<&'h str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| Error::transport(format!("S3 answer without {name}")))
}

/// `Last-Modified` (an HTTP date).
fn last_modified(headers: &http::HeaderMap) -> Result<SystemTime> {
    let value = header(headers, "last-modified")?;
    chrono::DateTime::parse_from_rfc2822(value)
        .map(SystemTime::from)
        .map_err(|_| Error::transport(format!("S3 answer with a bad Last-Modified: {value}")))
}

fn content_length(headers: &http::HeaderMap) -> Result<u64> {
    header(headers, "content-length")?
        .parse()
        .map_err(|_| Error::transport("S3 answer with a bad Content-Length"))
}

/// The object size of a `Content-Range: bytes a-b/size`.
fn range_total(value: &str) -> Option<u64> {
    value
        .strip_prefix("bytes ")?
        .split_once('/')?
        .1
        .parse()
        .ok()
}

#[cfg(test)]
mod tests;
