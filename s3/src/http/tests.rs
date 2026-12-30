use super::call::head_timeout;
use super::*;
use http::Method;

fn config(endpoint: &str) -> HttpConfig {
    HttpConfig {
        endpoint: endpoint.into(),
        bucket: "photos".into(),
        region: "garage".into(),
        access_key_id: "GK1".into(),
        secret_access_key: SecretString::from("very-secret-key"),
    }
}

#[test]
fn paths_are_path_style_with_keys_encoded_once() {
    let s3 = HttpS3::new(&config("http://nas.lan:3900")).expect("client");
    assert_eq!(s3.origin, "http://nas.lan:3900");
    assert_eq!(s3.host, "nas.lan:3900");
    assert_eq!(s3.path(None), "/photos");
    assert_eq!(s3.path(Some("a b/c#d%.jpg")), "/photos/a%20b/c%23d%25.jpg");
    assert_eq!(s3.path(Some("dir/")), "/photos/dir/");
    assert_eq!(s3.copy_source("x/ü"), "/photos/x/%C3%BC");
    let s3 = HttpS3::new(&config("https://host/s3/")).expect("client");
    assert_eq!(s3.path(Some("k")), "/s3/photos/k");
    assert!(HttpS3::new(&config("nas.lan")).is_err());
}

#[test]
fn nothing_prints_the_secret() {
    let c = config("http://nas.lan:3900");
    assert!(!format!("{c:?}").contains("very-secret-key"));
    let s3 = HttpS3::new(&c).expect("client");
    assert!(!format!("{s3:?}").contains("very-secret-key"));
}

#[test]
fn requests_carry_signed_headers_and_the_sorted_query() {
    let s3 = HttpS3::new(&config("http://nas.lan:3900")).expect("client");
    let call = Call::new(Method::PUT, Some("a b"))
        .query("uploadId", "u 1")
        .query("partNumber", "2")
        .header("if-none-match", "*")
        .body(Bytes::from_static(b"x"));
    let payload = sigv4::hex_sha256(b"x");
    let request = s3.request(&call, &payload).expect("request");
    assert_eq!(
        request.uri().to_string(),
        "http://nas.lan:3900/photos/a%20b?partNumber=2&uploadId=u%201"
    );
    let auth = request.headers()["authorization"].to_str().expect("ascii");
    assert!(
        auth.starts_with("AWS4-HMAC-SHA256 Credential=GK1/"),
        "{auth}"
    );
    assert!(auth.contains("/garage/s3/aws4_request"), "{auth}");
    assert!(
        auth.contains("SignedHeaders=host;if-none-match;x-amz-content-sha256;x-amz-date,"),
        "{auth}"
    );
    assert!(!auth.contains("very-secret-key"));
    assert_eq!(
        request.headers()["x-amz-content-sha256"],
        sigv4::hex_sha256(b"x").as_str()
    );
}

#[test]
fn timeouts_retries_and_ranges() {
    assert_eq!(head_timeout(0, 0), READ_TIMEOUT);
    assert_eq!(
        head_timeout(64 << 20, 0),
        READ_TIMEOUT + Duration::from_secs(4096)
    );
    // A server-side copy of 5 GiB gets 320 s more.
    assert_eq!(
        head_timeout(0, 5 << 30),
        READ_TIMEOUT + Duration::from_secs(320)
    );
    let copy = Call::new(Method::PUT, Some("k")).copying(5 << 30);
    assert_eq!(copy.head_timeout(), head_timeout(0, 5 << 30));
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
    assert_eq!(range_total("bytes 0-9/100"), Some(100));
    assert_eq!(range_total("bytes */100"), Some(100));
    assert_eq!(range_total("100"), None);
}

#[test]
fn error_answers_keep_code_and_message() {
    let e = service_error(
        http::StatusCode::FORBIDDEN,
        b"<Error><Code>SignatureDoesNotMatch</Code><Message>bad</Message></Error>",
    );
    assert_eq!(e, Error::service(403, "SignatureDoesNotMatch", "bad"));
    let e = service_error(http::StatusCode::NOT_FOUND, b"");
    assert_eq!((e.status(), e.code()), (Some(404), "Not Found"));
    assert!(error_in_ok(b"<CopyObjectResult><ETag>x</ETag></CopyObjectResult>").is_ok());
    let e = error_in_ok(b"<Error><Code>InternalError</Code><Message>m</Message></Error>")
        .expect_err("error in a 200");
    assert_eq!(e.code(), "InternalError");
    assert!(e.is_retryable());
}

#[test]
fn http_dates_parse() {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        "last-modified",
        "Wed, 30 Dec 2026 10:00:00 GMT".parse().expect("value"),
    );
    headers.insert("content-length", "12".parse().expect("value"));
    let t = last_modified(&headers).expect("date");
    assert_eq!(
        chrono::DateTime::<Utc>::from(t).to_rfc3339(),
        "2026-12-30T10:00:00+00:00"
    );
    assert_eq!(content_length(&headers).expect("length"), 12);
    assert!(last_modified(&http::HeaderMap::new()).is_err());
}

#[tokio::test]
async fn retries_stop_at_success_or_a_final_error_and_say_whether_they_ran() {
    let tries = std::sync::atomic::AtomicU32::new(0);
    let (result, retried) = retrying(|| async {
        match tries.fetch_add(1, std::sync::atomic::Ordering::Relaxed) {
            0 => Err(Error::service(503, "SlowDown", "")),
            n => Ok(n),
        }
    })
    .await;
    assert_eq!((result.expect("second try"), retried), (1, true));
    let (result, retried) =
        retrying(|| async { Err::<(), _>(Error::service(404, "NoSuchKey", "")) }).await;
    assert!(result.is_err());
    assert!(!retried, "a 404 is final");
}

/// A body of `chunks`, each sent after its pause.
fn slow_body(
    chunks: Vec<(u64, &'static str)>,
) -> http_body_util::StreamBody<
    impl futures_util::Stream<Item = std::result::Result<hyper::body::Frame<Bytes>, std::io::Error>>
    + Unpin,
> {
    let frames = futures_util::stream::iter(chunks).then(|(pause, data)| async move {
        tokio::time::sleep(Duration::from_millis(pause)).await;
        Ok(hyper::body::Frame::data(Bytes::from_static(
            data.as_bytes(),
        )))
    });
    http_body_util::StreamBody::new(Box::pin(frames))
}

#[tokio::test]
async fn a_trickling_answer_lives_while_each_pause_is_short() {
    let wait = Duration::from_millis(300);
    // 750 ms in all, more than `wait`, as a long copy's keep-alive spaces.
    let trickle = (0..5)
        .map(|_| (150, " "))
        .chain([(150, "<Done/>")])
        .collect();
    let body = collect_body(slow_body(trickle), wait).await.expect("alive");
    assert_eq!(body, Bytes::from_static(b"     <Done/>"));
    let stalled = vec![(0, " "), (900, "<Done/>")];
    let err = collect_body(slow_body(stalled), wait)
        .await
        .expect_err("one pause too long");
    assert!(err.to_string().contains("timed out"), "{err}");
}

#[tokio::test]
async fn payloads_are_hashed_inline_or_on_the_blocking_pool_alike() {
    use sha2::Digest;
    let x = Bytes::from_static(b"x");
    assert_eq!(
        payload_hash(&x).await.expect("hash"),
        "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"
    );
    let large = Bytes::from(vec![7u8; 3 << 20]);
    assert_eq!(
        payload_hash(&large).await.expect("hash"),
        hex::encode(sha2::Sha256::digest(&large))
    );
    assert_eq!(
        payload_hash(&Bytes::new()).await.expect("hash"),
        sigv4::EMPTY_SHA256
    );
}
