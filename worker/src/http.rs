//! The data requests to core: plain HTTP(S) with the worker token as
//! Bearer, separate from the control WebSocket so large bodies never block
//! it. Blocking (`ureq`), called from the ops' blocking threads.

use std::io::Read;
use std::ops::Range;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

use crate::api::{
    Envelope, content_path, multipart_content_type, result_path, thumbnail_multipart,
};
use crate::ops::{CoreData, OpError, Output};

/// Per-request timeout: a large original over a slow link must still fit.
const TIMEOUT: Duration = Duration::from_secs(600);

/// Client for core's `/api/worker/tasks/…` endpoints.
pub struct CoreHttp {
    agent: ureq::Agent,
    base: String,
    bearer: SecretString,
}

impl CoreHttp {
    pub fn new(base: &str, token: &SecretString) -> Self {
        let agent = ureq::Agent::new_with_config(
            ureq::config::Config::builder()
                .timeout_global(Some(TIMEOUT))
                .build(),
        );
        Self {
            agent,
            base: base.trim_end_matches('/').to_string(),
            bearer: SecretString::from(format!("Bearer {}", token.expose_secret())),
        }
    }

    /// Post a task's result. A 404 means the lease is gone (cancelled,
    /// expired, the connection dropped): the result is discarded
    /// ([`OpError::lease_lost`], no failure is reported).
    pub fn post_result(&self, task_id: Uuid, output: &Output) -> Result<(), OpError> {
        let url = format!("{}{}", self.base, result_path(task_id));
        let request = self
            .agent
            .post(&url)
            .header("Authorization", self.bearer.expose_secret());
        match output {
            Output::Json(result) => request.send_json(Envelope::new(result)),
            Output::Thumbnails(parts) => {
                let (content_type, body) = multipart(parts);
                request.header("Content-Type", content_type).send(&body[..])
            }
        }
        .map(|_| ())
        .map_err(|e| request_error("posting the result", e))
    }
}

impl CoreData for CoreHttp {
    fn content(
        &self,
        task_id: Uuid,
        range: Option<Range<u64>>,
        limit: u64,
    ) -> Result<Vec<u8>, OpError> {
        let url = format!("{}{}", self.base, content_path(task_id));
        let mut request = self
            .agent
            .get(&url)
            .header("Authorization", self.bearer.expose_secret());
        if let Some(r) = range.as_ref().filter(|r| r.end > r.start) {
            request = request.header("Range", format!("bytes={}-{}", r.start, r.end - 1));
        }
        let response = request
            .call()
            .map_err(|e| request_error("fetching the content", e))?;
        let mut body = Vec::new();
        // One byte over the limit tells "too large" from "exactly the limit".
        response
            .into_body()
            .into_reader()
            .take(limit.saturating_add(1))
            .read_to_end(&mut body)
            .map_err(|e| OpError::retryable(format!("reading the content: {e}")))?;
        if body.len() as u64 > limit {
            return Err(OpError::permanent(format!("content exceeds {limit} bytes")));
        }
        Ok(body)
    }
}

/// The `Content-Type` and body of a thumbnails result, with a random
/// boundary that occurs in no part.
fn multipart(parts: &[(&'static str, Vec<u8>)]) -> (String, Vec<u8>) {
    let parts: Vec<(&str, &[u8])> = parts.iter().map(|(n, d)| (*n, d.as_slice())).collect();
    let boundary = loop {
        let candidate = format!("bbthumb{}", Uuid::new_v4().simple());
        let needle = candidate.as_bytes();
        if !parts
            .iter()
            .any(|(_, d)| d.windows(needle.len()).any(|w| w == needle))
        {
            break candidate;
        }
    };
    (
        multipart_content_type(&boundary),
        thumbnail_multipart(&boundary, &parts),
    )
}

/// 404: the task is no longer this worker's (or its content was
/// garbage-collected and core completed it). 409 (content being re-hashed),
/// 408, 429, 5xx and transport errors may heal; any other 4xx will not.
fn request_error(what: &str, e: ureq::Error) -> OpError {
    match e {
        ureq::Error::StatusCode(404) => OpError::lease_lost(format!("{what}: HTTP 404")),
        ureq::Error::StatusCode(code)
            if (400..500).contains(&code) && ![408, 409, 429].contains(&code) =>
        {
            OpError::permanent(format!("{what}: HTTP {code}"))
        }
        other => OpError::retryable(format!("{what}: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_errors_are_permanent_and_the_rest_retryable() {
        let lost = request_error("x", ureq::Error::StatusCode(404));
        assert!(lost.lease_lost && !lost.retryable);
        let bad = request_error("x", ureq::Error::StatusCode(400));
        assert!(!bad.lease_lost && !bad.retryable);
        assert!(request_error("x", ureq::Error::StatusCode(409)).retryable);
        assert!(request_error("x", ureq::Error::StatusCode(429)).retryable);
        assert!(request_error("x", ureq::Error::StatusCode(503)).retryable);
        assert!(request_error("x", ureq::Error::ConnectionFailed).retryable);
    }

    #[test]
    fn thumbnails_go_as_one_multipart_body() {
        let (content_type, body) = multipart(&[("mini", b"RIFF0000WEBP".to_vec())]);
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .expect("multipart");
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.starts_with(&format!("--{boundary}\r\n")), "{text}");
        assert!(text.contains("name=\"mini\""), "{text}");
        assert!(text.ends_with(&format!("--{boundary}--\r\n")), "{text}");
    }

    #[test]
    fn the_base_url_is_normalized() {
        let http = CoreHttp::new("http://core:3000/", &SecretString::from("bbwrk_t"));
        assert_eq!(http.base, "http://core:3000");
    }
}
