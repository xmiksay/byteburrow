//! AWS Signature Version 4 with S3's rules (the path is encoded once and
//! never normalized), header-based. Every step is a pure function of its
//! inputs, so a server can rebuild the canonical request of a request it
//! received and compare signatures (#98). Checked against AWS's published
//! test vectors (`testdata/sigv4/`, `sigv4_tests.rs`).

use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sha2::Sha256;

pub const ALGORITHM: &str = "AWS4-HMAC-SHA256";
/// SHA-256 of an empty payload.
pub const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Everything but SigV4's unreserved characters `A-Za-z0-9-._~`.
const ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
/// The same with `/` kept: an object key in a path.
const ENCODE_PATH: &AsciiSet = &ENCODE.remove(b'/');

/// SigV4's URI encoding of `input`; `keep_slash` for a path (an object
/// key), not for a query key or value.
pub fn uri_encode(input: &str, keep_slash: bool) -> String {
    let set = if keep_slash { ENCODE_PATH } else { ENCODE };
    utf8_percent_encode(input, set).to_string()
}

/// Hex SHA-256 of `data` (ring's assembly implementation: a payload of a
/// multipart part is several MiB).
pub fn hex_sha256(data: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, data))
}

/// The parts of a request that are signed.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub method: &'a str,
    /// The path as sent: already [`uri_encode`]d.
    pub canonical_uri: &'a str,
    /// Query parameters, decoded (encoded here).
    pub query: &'a [(String, String)],
    /// The signed headers, any name case, in the order sent (repeated
    /// names are joined with `,`).
    pub headers: &'a [(String, String)],
    /// Hex SHA-256 of the body (or `UNSIGNED-PAYLOAD`).
    pub payload_hash: &'a str,
}

/// The canonical query string: pairs encoded, sorted by key then value.
pub fn canonical_query(query: &[(String, String)]) -> String {
    let mut pairs: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (uri_encode(k, false), uri_encode(v, false)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// The canonical headers block (each line ending in `\n`) and the signed
/// header list: names lowercased and sorted, values trimmed with runs of
/// spaces collapsed.
pub fn canonical_headers(headers: &[(String, String)]) -> (String, String) {
    let mut merged: Vec<(String, String)> = Vec::new();
    for (name, value) in headers {
        let name = name.to_ascii_lowercase();
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        match merged.iter_mut().find(|(n, _)| *n == name) {
            Some((_, v)) => {
                v.push(',');
                v.push_str(&value);
            }
            None => merged.push((name, value)),
        }
    }
    merged.sort_by(|a, b| a.0.cmp(&b.0));
    let block = merged.iter().map(|(n, v)| format!("{n}:{v}\n")).collect();
    let signed = merged
        .iter()
        .map(|(n, _)| n.as_str())
        .collect::<Vec<_>>()
        .join(";");
    (block, signed)
}

pub fn canonical_request(r: &Request<'_>) -> String {
    let (headers, signed) = canonical_headers(r.headers);
    format!(
        "{}\n{}\n{}\n{headers}\n{signed}\n{}",
        r.method,
        r.canonical_uri,
        canonical_query(r.query),
        r.payload_hash
    )
}

/// `20150830T123600Z`.
pub fn amz_date(time: DateTime<Utc>) -> String {
    time.format("%Y%m%dT%H%M%SZ").to_string()
}

/// `<date>/<region>/<service>/aws4_request`.
pub fn scope(date: &str, region: &str, service: &str) -> String {
    format!("{date}/{region}/{service}/aws4_request")
}

pub fn string_to_sign(amz_date: &str, scope: &str, canonical_request: &str) -> String {
    format!(
        "{ALGORITHM}\n{amz_date}\n{scope}\n{}",
        hex_sha256(canonical_request.as_bytes())
    )
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    // An HMAC key may have any length.
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC takes any key size");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

/// The signing key of `secret` for one day (`YYYYMMDD`), region, service.
pub fn signing_key(secret: &str, date: &str, region: &str, service: &str) -> [u8; 32] {
    let k = hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k = hmac(&k, region.as_bytes());
    let k = hmac(&k, service.as_bytes());
    hmac(&k, b"aws4_request")
}

pub fn signature(signing_key: &[u8; 32], string_to_sign: &str) -> String {
    hex::encode(hmac(signing_key, string_to_sign.as_bytes()))
}

/// The credentials a request is signed with. No `Debug`: it holds the
/// secret in the clear only for the duration of a signing.
pub struct Credentials<'a> {
    pub access_key_id: &'a str,
    pub secret_access_key: &'a str,
    pub region: &'a str,
    pub service: &'a str,
}

/// The `Authorization` header of `request` at `time` (whose `x-amz-date`
/// header, `amz_date(time)`, must be among the signed headers).
pub fn authorization(
    request: &Request<'_>,
    creds: &Credentials<'_>,
    time: DateTime<Utc>,
) -> String {
    let date = time.format("%Y%m%d").to_string();
    let scope = scope(&date, creds.region, creds.service);
    let canonical = canonical_request(request);
    let to_sign = string_to_sign(&amz_date(time), &scope, &canonical);
    let key = signing_key(creds.secret_access_key, &date, creds.region, creds.service);
    let (_, signed) = canonical_headers(request.headers);
    format!(
        "{ALGORITHM} Credential={}/{scope}, SignedHeaders={signed}, Signature={}",
        creds.access_key_id,
        signature(&key, &to_sign)
    )
}
