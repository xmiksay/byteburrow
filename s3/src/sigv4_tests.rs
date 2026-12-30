//! SigV4 against AWS's published vectors: the aws-c-auth suite in
//! `testdata/sigv4/` (see its README for source and license) and the
//! S3-specific examples of the Amazon S3 API Reference ("Signature
//! Calculations for the Authorization Header: Transferring Payload in a
//! Single Chunk").

use chrono::{DateTime, Utc};
use percent_encoding::percent_decode_str;
use std::path::{Path, PathBuf};

use crate::sigv4::*;

fn vectors() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/sigv4");
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("vector dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_else(|e| panic!("{dir:?}/{name}: {e}"))
}

fn decode(s: &str) -> String {
    percent_decode_str(s)
        .decode_utf8()
        .expect("utf-8")
        .into_owned()
}

struct Parsed {
    method: String,
    uri: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: String,
}

/// `request.txt`: request line, `Name:value` headers (a line starting with
/// whitespace continues the previous value), blank line, body.
fn parse(raw: &str) -> Parsed {
    let (head, body) = raw.split_once("\n\n").unwrap_or((raw, ""));
    let mut lines = head.lines();
    let request_line = lines.next().expect("request line");
    let mut parts = request_line.split(' ');
    let method = parts.next().expect("method").to_string();
    let target = parts.next().expect("target");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect();
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.starts_with([' ', '\t']) {
            let last = headers.last_mut().expect("continued header");
            last.1.push(' ');
            last.1.push_str(line.trim());
        } else {
            let (name, value) = line.split_once(':').expect("header");
            headers.push((name.to_string(), value.to_string()));
        }
    }
    Parsed {
        method,
        uri: uri_encode(&decode(path), true),
        query,
        headers,
        body: body.to_string(),
    }
}

#[test]
fn aws_c_auth_vectors_match_canonical_request_string_to_sign_and_signature() {
    let dirs = vectors();
    assert!(dirs.len() >= 20, "vectors missing: {dirs:?}");
    for dir in dirs {
        let ctx: serde_json::Value =
            serde_json::from_str(&read(&dir, "context.json")).expect("json");
        let time: DateTime<Utc> = ctx["timestamp"]
            .as_str()
            .and_then(|t| t.parse().ok())
            .expect("timestamp");
        let mut req = parse(&read(&dir, "request.txt"));
        let payload = hex_sha256(req.body.as_bytes());
        req.headers.push(("X-Amz-Date".into(), amz_date(time)));
        if ctx["sign_body"].as_bool() == Some(true) {
            req.headers
                .push(("X-Amz-Content-Sha256".into(), payload.clone()));
        }
        let request = Request {
            method: &req.method,
            canonical_uri: &req.uri,
            query: &req.query,
            headers: &req.headers,
            payload_hash: &payload,
        };
        let canonical = canonical_request(&request);
        assert_eq!(
            canonical,
            read(&dir, "header-canonical-request.txt"),
            "{dir:?}"
        );
        let region = ctx["region"].as_str().expect("region");
        let service = ctx["service"].as_str().expect("service");
        let date = time.format("%Y%m%d").to_string();
        let to_sign = string_to_sign(&amz_date(time), &scope(&date, region, service), &canonical);
        assert_eq!(to_sign, read(&dir, "header-string-to-sign.txt"), "{dir:?}");
        let secret = ctx["credentials"]["secret_access_key"]
            .as_str()
            .expect("secret");
        let key = signing_key(secret, &date, region, service);
        let expected = read(&dir, "header-signature.txt");
        assert_eq!(signature(&key, &to_sign), expected.trim(), "{dir:?}");
        let creds = Credentials {
            access_key_id: ctx["credentials"]["access_key_id"].as_str().expect("id"),
            secret_access_key: secret,
            region,
            service,
        };
        assert!(authorization(&request, &creds, time).ends_with(expected.trim()));
    }
}

const S3_TIME: &str = "2013-05-24T00:00:00Z";
const S3_HOST: &str = "examplebucket.s3.amazonaws.com";

fn s3_signature(
    method: &str,
    uri: &str,
    query: &[(&str, &str)],
    extra: &[(&str, &str)],
    payload: &str,
) -> String {
    let time: DateTime<Utc> = S3_TIME.parse().expect("time");
    let mut headers = vec![
        ("Host".to_string(), S3_HOST.to_string()),
        ("x-amz-content-sha256".into(), payload.to_string()),
        ("x-amz-date".into(), amz_date(time)),
    ];
    headers.extend(extra.iter().map(|(n, v)| (n.to_string(), v.to_string())));
    let query: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let request = Request {
        method,
        canonical_uri: uri,
        query: &query,
        headers: &headers,
        payload_hash: payload,
    };
    let creds = Credentials {
        access_key_id: "AKIAIOSFODNN7EXAMPLE",
        secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        region: "us-east-1",
        service: "s3",
    };
    let auth = authorization(&request, &creds, time);
    auth.rsplit_once("Signature=")
        .expect("signature")
        .1
        .to_string()
}

#[test]
fn s3_api_reference_examples_match() {
    // GET Object with a Range header.
    assert_eq!(
        s3_signature(
            "GET",
            "/test.txt",
            &[],
            &[("Range", "bytes=0-9")],
            EMPTY_SHA256
        ),
        "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
    );
    // PUT Object: the `$` of the key is encoded once.
    let body = "Welcome to Amazon S3.";
    assert_eq!(
        s3_signature(
            "PUT",
            &format!("/{}", uri_encode("test$file.text", true)),
            &[],
            &[
                ("Date", "Fri, 24 May 2013 00:00:00 GMT"),
                ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
            ],
            &hex_sha256(body.as_bytes()),
        ),
        "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
    );
    // GET Bucket lifecycle: a sub-resource with an empty value.
    assert_eq!(
        s3_signature("GET", "/", &[("lifecycle", "")], &[], EMPTY_SHA256),
        "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"
    );
    // GET Bucket (list objects).
    assert_eq!(
        s3_signature(
            "GET",
            "/",
            &[("max-keys", "2"), ("prefix", "J")],
            &[],
            EMPTY_SHA256
        ),
        "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
    );
}

#[test]
fn keys_are_encoded_once_with_slashes_kept() {
    assert_eq!(uri_encode("a b/c+d%e~f/", true), "a%20b/c%2Bd%25e~f/");
    assert_eq!(uri_encode("a/b", false), "a%2Fb");
    assert_eq!(uri_encode("ü", true), "%C3%BC");
}
