//! The contract suite: every case runs against the in-memory client and
//! against the HTTP client talking to an in-process `s3s` + `s3s-fs`
//! server (SigV4 verified by `s3s`, listings URL-encoded by [`crate::fake`]).
//! No external S3 server.

use bytes::Bytes;
use secrecy::SecretString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::memory::MemoryS3;
use crate::ops::copy_in_parts;
use crate::{
    HttpConfig, HttpS3, ListRequest, S3Client, collect, copy, delete_many, list_all, list_dirs,
};

const ACCESS_KEY: &str = "contract-access-key";
const SECRET_KEY: &str = "contract-secret-key";
const BUCKET: &str = "contract";
const MIB: usize = 1024 * 1024;

/// An `s3s-fs` server on a free local port, rooted next to the test binary
/// (never `/tmp`); the directory goes with it.
struct Fake {
    root: PathBuf,
    endpoint: String,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fake {
    async fn start() -> Self {
        Self::start_with(Default::default()).await
    }

    async fn start_with(faults: std::sync::Arc<crate::fake::Faults>) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = format!(
            "{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        );
        let root = std::env::current_exe()
            .expect("test binary path")
            .with_file_name(format!("s3-contract-{id}"));
        std::fs::create_dir_all(root.join(BUCKET)).expect("bucket dir");
        let (endpoint, server) =
            crate::fake::serve_with(&root, ACCESS_KEY, SECRET_KEY, faults).await;
        Self {
            root,
            endpoint,
            server,
        }
    }

    fn client(&self, bucket: &str, secret: &str) -> HttpS3 {
        HttpS3::new(&HttpConfig {
            endpoint: self.endpoint.clone(),
            bucket: bucket.into(),
            region: "garage".into(),
            access_key_id: ACCESS_KEY.into(),
            secret_access_key: SecretString::from(secret),
        })
        .expect("client")
    }
}

/// Generates one test per case and target.
macro_rules! contract {
    ($($case:ident),* $(,)?) => {
        mod memory {
            $(
                #[tokio::test]
                async fn $case() {
                    super::$case(&crate::memory::MemoryS3::new()).await;
                }
            )*
        }
        mod http {
            $(
                #[tokio::test]
                async fn $case() {
                    let fake = super::Fake::start().await;
                    super::$case(&fake.client(super::BUCKET, super::SECRET_KEY)).await;
                }
            )*
        }
    };
}

contract!(
    objects_round_trip,
    ranges_read_a_slice_and_report_the_whole_size,
    if_none_match_refuses_an_existing_key,
    keys_are_sent_exactly,
    listed_keys_keep_whitespace_and_control_characters,
    directory_markers_are_written_and_deleted,
    listings_paginate_and_group_by_delimiter,
    copies_are_server_side,
    multipart_uploads_appear_only_when_completed,
    part_numbers_run_from_one_to_ten_thousand,
    multipart_completion_can_be_conditional,
    multipart_completion_needs_parts_of_five_mib_but_the_last,
    multipart_completion_needs_ascending_parts,
    copies_in_parts_concatenate_ranges,
    batch_deletes_ignore_absent_keys,
    batch_deletes_carry_any_key,
);

async fn read(c: &dyn S3Client, key: &str) -> Bytes {
    collect(c.get_object(key, None).await.expect("get").body)
        .await
        .expect("body")
}

fn part(number: u32, etag: &str, size: usize) -> crate::CompletedPart {
    crate::CompletedPart {
        number,
        etag: etag.to_string(),
        size: size as u64,
    }
}

fn data(len: usize, seed: u8) -> Bytes {
    (0..len).map(|i| (i % 251) as u8 ^ seed).collect()
}

async fn objects_round_trip(c: &dyn S3Client) {
    c.head_bucket().await.expect("bucket");
    c.put_object("a/one.txt", Bytes::from("hello"), false)
        .await
        .expect("put");
    assert_eq!(read(c, "a/one.txt").await, "hello");
    let meta = c.head_object("a/one.txt").await.expect("head");
    assert_eq!((meta.key.as_str(), meta.size), ("a/one.txt", 5));
    let got = c.get_object("a/one.txt", None).await.expect("get");
    assert_eq!(got.size, 5);
    c.put_object("a/one.txt", Bytes::from("replaced"), false)
        .await
        .expect("overwrite");
    assert_eq!(read(c, "a/one.txt").await, "replaced");
    c.put_object("empty", Bytes::new(), false)
        .await
        .expect("empty");
    assert_eq!(c.head_object("empty").await.expect("head").size, 0);
    c.delete_object("a/one.txt").await.expect("delete");
    let missing = c.head_object("a/one.txt").await.expect_err("gone");
    assert!(missing.is_not_found(), "{missing}");
    let missing = c.get_object("a/one.txt", None).await.err().expect("gone");
    assert!(missing.is_not_found(), "{missing}");
    c.delete_object("a/one.txt").await.expect("absent is fine");
}

async fn ranges_read_a_slice_and_report_the_whole_size(c: &dyn S3Client) {
    c.put_object("r", Bytes::from("0123456789"), false)
        .await
        .expect("put");
    let got = c.get_object("r", Some(2..5)).await.expect("range");
    assert_eq!(got.size, 10);
    assert_eq!(collect(got.body).await.expect("body"), "234");
    let got = c.get_object("r", Some(9..10)).await.expect("last byte");
    assert_eq!(collect(got.body).await.expect("body"), "9");
    // An end past the object is clamped (core's read path then sees the
    // short answer), a start past it is unsatisfiable.
    let got = c.get_object("r", Some(8..20)).await.expect("clamped");
    assert_eq!(got.size, 10);
    assert_eq!(collect(got.body).await.expect("body"), "89");
    let err = c.get_object("r", Some(10..20)).await.err().expect("past");
    assert_eq!(err.status(), Some(416), "{err}");
}

async fn if_none_match_refuses_an_existing_key(c: &dyn S3Client) {
    c.put_object("new", Bytes::from("1"), true)
        .await
        .expect("first create");
    let err = c
        .put_object("new", Bytes::from("2"), true)
        .await
        .expect_err("exists");
    assert!(err.is_precondition_failed(), "{err}");
    assert_eq!(read(c, "new").await, "1");
    c.put_object("new", Bytes::from("3"), false)
        .await
        .expect("plain put replaces");
    assert_eq!(read(c, "new").await, "3");
}

async fn keys_are_sent_exactly(c: &dyn S3Client) {
    let keys = [
        "k/a b.txt",
        "k/plus+sign",
        "k/100%.txt",
        "k/hash#q?.jpg",
        "k/tilde~-_.x",
        "k/ünï €.jpg",
        "k/amp&eq=;,.txt",
        "k/(paren)[br]{c}'q'@!$.txt",
    ];
    for (i, key) in keys.iter().enumerate() {
        c.put_object(key, Bytes::from(format!("v{i}")), false)
            .await
            .unwrap_or_else(|e| panic!("{key}: {e}"));
    }
    for (i, key) in keys.iter().enumerate() {
        assert_eq!(read(c, key).await, format!("v{i}"), "{key}");
    }
    let mut listed: Vec<String> = list_all(c, "k/")
        .await
        .expect("list")
        .into_iter()
        .map(|o| o.key)
        .collect();
    let mut want: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
    listed.sort();
    want.sort();
    assert_eq!(listed, want);
    copy(c, "k/100%.txt", "k/copy of 100%.txt")
        .await
        .expect("copy");
    assert_eq!(read(c, "k/copy of 100%.txt").await, "v2");
}

/// Listings come back URL-encoded: an XML text would lose a key's leading
/// or trailing whitespace.
async fn listed_keys_keep_whitespace_and_control_characters(c: &dyn S3Client) {
    let keys = ["w/ lead", "w/trail ", "w/dir /x", "w/a\tb", "w/plus+ sign"];
    for key in keys {
        c.put_object(key, Bytes::from("x"), false)
            .await
            .unwrap_or_else(|e| panic!("{key:?}: {e}"));
    }
    let mut listed: Vec<String> = list_all(c, "w/")
        .await
        .expect("list")
        .into_iter()
        .map(|o| o.key)
        .collect();
    listed.sort();
    let mut want = keys.map(String::from).to_vec();
    want.sort();
    assert_eq!(listed, want);
    // A key in an XML body (`DeleteObjects`) or a copy source header
    // keeps its whitespace too.
    copy(c, "w/trail ", "w/copy ").await.expect("copy");
    assert_eq!(read(c, "w/copy ").await, "x");
    c.delete_object("w/copy ").await.expect("delete");
    let mut dirs = list_dirs(c, "w/").await.expect("dirs");
    dirs.sort();
    assert_eq!(dirs, ["dir "]);
    c.put_object(" top/x", Bytes::from("x"), false)
        .await
        .expect("put");
    assert!(
        list_dirs(c, "")
            .await
            .expect("top")
            .contains(&" top".to_string()),
        "a top-level folder starting with a space"
    );
}

async fn directory_markers_are_written_and_deleted(c: &dyn S3Client) {
    c.put_object("dir/", Bytes::new(), false)
        .await
        .expect("marker");
    c.put_object("dir/sub dir/", Bytes::new(), false)
        .await
        .expect("nested marker");
    let marker = c.head_object("dir/sub dir/").await.expect("head marker");
    assert_eq!(marker.size, 0);
    c.delete_object("dir/sub dir/")
        .await
        .expect("delete nested");
    let gone = c.head_object("dir/sub dir/").await.expect_err("deleted");
    assert!(gone.is_not_found(), "{gone}");
    c.delete_object("dir/").await.expect("delete marker");
    c.delete_object("dir/").await.expect("absent is fine");
}

async fn listings_paginate_and_group_by_delimiter(c: &dyn S3Client) {
    for key in ["p/a", "p/b", "p/c", "p/d/1", "p/d/2", "p/e/1", "q/x"] {
        c.put_object(key, Bytes::from("x"), false)
            .await
            .expect("put");
    }
    let first = c
        .list_objects_v2(ListRequest {
            prefix: "p/",
            max_keys: Some(2),
            ..Default::default()
        })
        .await
        .expect("page 1");
    let keys: Vec<_> = first.objects.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(keys, ["p/a", "p/b"]);
    assert_eq!(first.objects[0].size, 1);
    let token = first.next_token.clone().expect("more pages");
    let second = c
        .list_objects_v2(ListRequest {
            prefix: "p/",
            max_keys: Some(2),
            continuation_token: Some(&token),
            ..Default::default()
        })
        .await
        .expect("page 2");
    let keys: Vec<_> = second.objects.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(keys, ["p/c", "p/d/1"]);
    let all: Vec<_> = list_all(c, "p/")
        .await
        .expect("all")
        .into_iter()
        .map(|o| o.key)
        .collect();
    assert_eq!(all, ["p/a", "p/b", "p/c", "p/d/1", "p/d/2", "p/e/1"]);
    let grouped = c
        .list_objects_v2(ListRequest {
            prefix: "p/",
            delimiter: Some("/"),
            ..Default::default()
        })
        .await
        .expect("grouped");
    let keys: Vec<_> = grouped.objects.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(keys, ["p/a", "p/b", "p/c"]);
    assert_eq!(grouped.common_prefixes, ["p/d/", "p/e/"]);
    assert!(grouped.next_token.is_none());
    assert_eq!(list_dirs(c, "").await.expect("top"), ["p", "q"]);
    assert_eq!(list_dirs(c, "p/").await.expect("dirs"), ["d", "e"]);
    assert!(list_all(c, "none/").await.expect("empty").is_empty());
}

async fn copies_are_server_side(c: &dyn S3Client) {
    c.put_object("src", Bytes::from("payload"), false)
        .await
        .expect("put");
    c.copy_object("src", "dst/copy", 7).await.expect("copy");
    assert_eq!(read(c, "dst/copy").await, "payload");
    assert_eq!(read(c, "src").await, "payload");
    let err = copy(c, "missing", "dst/x").await.expect_err("no source");
    assert!(err.is_not_found(), "{err}");
}

async fn multipart_uploads_appear_only_when_completed(c: &dyn S3Client) {
    let (one, two) = (data(5 * MIB, 1), data(1000, 2));
    let id = c.create_multipart("big").await.expect("create");
    let e1 = c
        .upload_part("big", &id, 1, one.clone())
        .await
        .expect("part 1");
    let e2 = c
        .upload_part("big", &id, 2, two.clone())
        .await
        .expect("part 2");
    assert!(
        c.head_object("big").await.is_err(),
        "invisible until complete"
    );
    let parts = [part(1, &e1, one.len()), part(2, &e2, two.len())];
    c.complete_multipart("big", &id, &parts, false)
        .await
        .expect("complete");
    let got = read(c, "big").await;
    assert_eq!(got.len(), one.len() + two.len());
    assert_eq!(&got[..one.len()], &one[..]);
    assert_eq!(&got[one.len()..], &two[..]);
    let id = c.create_multipart("aborted").await.expect("create");
    let etag = c
        .upload_part("aborted", &id, 1, Bytes::from("x"))
        .await
        .expect("part");
    c.abort_multipart("aborted", &id).await.expect("abort");
    let parts = [part(1, &etag, 1)];
    assert!(
        c.complete_multipart("aborted", &id, &parts, false)
            .await
            .is_err()
    );
    assert!(c.head_object("aborted").await.is_err());
    let err = c
        .abort_multipart("aborted", &id)
        .await
        .expect_err("aborted already");
    assert_eq!((err.status(), err.code()), (Some(404), "NoSuchUpload"));
}

async fn part_numbers_run_from_one_to_ten_thousand(c: &dyn S3Client) {
    let id = c.create_multipart("numbers").await.expect("create");
    for number in [0, 10_001] {
        let err = c
            .upload_part("numbers", &id, number, Bytes::from("x"))
            .await
            .expect_err("out of range");
        assert_eq!(err.status(), Some(400), "{number}: {err}");
    }
    c.upload_part("numbers", &id, 10_000, Bytes::from("x"))
        .await
        .expect("the last number");
    c.abort_multipart("numbers", &id).await.expect("abort");
}

async fn multipart_completion_can_be_conditional(c: &dyn S3Client) {
    c.put_object("taken", Bytes::from("old"), false)
        .await
        .expect("put");
    let id = c.create_multipart("taken").await.expect("create");
    let etag = c
        .upload_part("taken", &id, 1, Bytes::from("new"))
        .await
        .expect("part");
    let parts = [part(1, &etag, 3)];
    let err = c
        .complete_multipart("taken", &id, &parts, true)
        .await
        .expect_err("exists");
    assert!(err.is_precondition_failed(), "{err}");
    assert_eq!(read(c, "taken").await, "old");
    // The refused upload is still there: completing it unconditionally
    // replaces the object (core's `put_new` over an unclaimed object).
    c.complete_multipart("taken", &id, &parts, false)
        .await
        .expect("complete after the 412");
    assert_eq!(read(c, "taken").await, "new");
}

async fn multipart_completion_needs_parts_of_five_mib_but_the_last(c: &dyn S3Client) {
    let id = c.create_multipart("parts").await.expect("create");
    let small = c
        .upload_part("parts", &id, 1, Bytes::from("small"))
        .await
        .expect("part 1");
    let last = c
        .upload_part("parts", &id, 2, Bytes::from("last"))
        .await
        .expect("part 2");
    let parts = [part(1, &small, 5), part(2, &last, 4)];
    let err = c
        .complete_multipart("parts", &id, &parts, false)
        .await
        .expect_err("a small middle part");
    assert_eq!((err.status(), err.code()), (Some(400), "EntityTooSmall"));
    let err = c
        .complete_multipart("parts", &id, &[], false)
        .await
        .expect_err("no parts");
    assert_eq!(err.status(), Some(400), "{err}");
    assert!(c.head_object("parts").await.is_err());
    c.abort_multipart("parts", &id).await.expect("abort");
}

async fn multipart_completion_needs_ascending_parts(c: &dyn S3Client) {
    let id = c.create_multipart("order").await.expect("create");
    let first = c
        .upload_part("order", &id, 1, data(5 * MIB, 1))
        .await
        .expect("part 1");
    let last = c
        .upload_part("order", &id, 2, Bytes::from("last"))
        .await
        .expect("part 2");
    let (first, last) = (part(1, &first, 5 * MIB), part(2, &last, 4));
    let err = c
        .complete_multipart("order", &id, &[last.clone(), first.clone()], false)
        .await
        .expect_err("descending");
    // AWS (and `MemoryS3`) name it `InvalidPartOrder`, s3s-fs `InvalidRequest`.
    assert_eq!(err.status(), Some(400), "{err}");
    assert!(
        ["InvalidPartOrder", "InvalidRequest"].contains(&err.code()),
        "{err}"
    );
    assert!(c.head_object("order").await.is_err());
    c.complete_multipart("order", &id, &[first, last], false)
        .await
        .expect("ascending");
    assert_eq!(
        c.head_object("order").await.expect("head").size,
        5 * MIB as u64 + 4
    );
}

async fn copies_in_parts_concatenate_ranges(c: &dyn S3Client) {
    let body = data(12 * MIB + 7, 3);
    c.put_object("whole", body.clone(), false)
        .await
        .expect("put");
    copy_in_parts(c, "whole", "copied", body.len() as u64, 5 * MIB as u64)
        .await
        .expect("multipart copy");
    assert_eq!(read(c, "copied").await, body);
    let err = copy_in_parts(c, "absent", "never", 10, 5)
        .await
        .expect_err("no source");
    assert!(err.is_not_found(), "{err}");
    assert!(c.head_object("never").await.is_err());
}

/// A carriage return in an XML body would arrive as a line feed (another
/// key); a control character XML cannot carry at all is deleted alone.
async fn batch_deletes_carry_any_key(c: &dyn S3Client) {
    let gone = ["x/cr\r", "x/lf\n", "x/tab\t", "x/ctl\u{1}"];
    for key in gone.into_iter().chain(["x/cr\n", "x/ctl"]) {
        c.put_object(key, Bytes::from("x"), false)
            .await
            .unwrap_or_else(|e| panic!("{key:?}: {e}"));
    }
    delete_many(c, &gone.map(String::from))
        .await
        .expect("delete");
    let mut left: Vec<_> = list_all(c, "x/")
        .await
        .expect("list")
        .into_iter()
        .map(|o| o.key)
        .collect();
    left.sort();
    assert_eq!(left, ["x/cr\n", "x/ctl"]);
}

/// A completion whose answer was lost is retried, finds the upload gone
/// and takes the object as its own only when it has the parts' size.
#[tokio::test]
async fn a_lost_completion_answer_is_taken_only_for_an_object_of_its_size() {
    let faults = std::sync::Arc::new(crate::fake::Faults::default());
    let fake = Fake::start_with(faults.clone()).await;
    let c = fake.client(BUCKET, SECRET_KEY);
    for (key, claimed, ok) in [("lost", 3, true), ("lost-other", 4, false)] {
        let id = c.create_multipart(key).await.expect("create");
        let etag = c
            .upload_part(key, &id, 1, Bytes::from("abc"))
            .await
            .expect("part");
        faults.lost_completions.store(1, Ordering::SeqCst);
        let got = c
            .complete_multipart(key, &id, &[part(1, &etag, claimed)], false)
            .await;
        assert_eq!(got.is_ok(), ok, "{key}: {got:?}");
        assert_eq!(read(&c, key).await, "abc", "{key}");
    }
}

async fn batch_deletes_ignore_absent_keys(c: &dyn S3Client) {
    let all = [
        "d/1", "d/2 x", "d/3", "d/ lead", "d/lead", "d/trail ", "d/trail",
    ];
    for key in all {
        c.put_object(key, Bytes::from("x"), false)
            .await
            .expect("put");
    }
    let keys: Vec<String> = ["d/1", "d/2 x", "d/absent", "d/ lead", "d/trail "]
        .map(String::from)
        .to_vec();
    delete_many(c, &keys).await.expect("delete");
    let left: Vec<_> = list_all(c, "d/")
        .await
        .expect("list")
        .into_iter()
        .map(|o| o.key)
        .collect();
    assert_eq!(left, ["d/3", "d/lead", "d/trail"]);
    delete_many(c, &[]).await.expect("nothing to delete");
}

#[tokio::test]
async fn the_http_client_reports_bad_credentials_and_missing_buckets() {
    let fake = Fake::start().await;
    let wrong = fake.client(BUCKET, "wrong-secret");
    let err = wrong.head_object("x").await.expect_err("refused");
    assert_eq!(err.status(), Some(403), "{err}");
    let err = wrong
        .list_objects_v2(ListRequest::default())
        .await
        .expect_err("refused");
    assert_eq!(err.code(), "SignatureDoesNotMatch", "{err}");
    let missing = fake.client("no-such-bucket", SECRET_KEY);
    let err = missing.head_bucket().await.expect_err("no bucket");
    assert!(err.is_not_found(), "{err}");
    let err = missing
        .list_objects_v2(ListRequest::default())
        .await
        .expect_err("no bucket");
    assert_eq!(err.code(), "NoSuchBucket", "{err}");
}

#[tokio::test]
async fn an_unreachable_endpoint_is_a_transport_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let client = HttpS3::new(&HttpConfig {
        endpoint: format!("http://{addr}"),
        bucket: BUCKET.into(),
        region: "garage".into(),
        access_key_id: ACCESS_KEY.into(),
        secret_access_key: SecretString::from(SECRET_KEY),
    })
    .expect("client");
    let err = client.head_bucket().await.expect_err("nobody listens");
    assert_eq!(err.status(), None, "{err}");
}

#[tokio::test]
async fn the_memory_client_exposes_its_state_for_tests() {
    let m = MemoryS3::new();
    m.put_object("a", Bytes::from("1"), false)
        .await
        .expect("put");
    let id = m.create_multipart("b").await.expect("create");
    assert_eq!(m.keys(), ["a"]);
    assert_eq!(m.object("a").as_deref(), Some(&b"1"[..]));
    assert_eq!(m.open_uploads(), 1);
    m.abort_multipart("b", &id).await.expect("abort");
    assert_eq!(m.open_uploads(), 0);
}
