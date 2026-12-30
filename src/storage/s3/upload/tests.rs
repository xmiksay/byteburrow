//! Staging against the in-memory S3 client (`byteburrow-s3`, feature
//! `memory`).

use byteburrow_s3::memory::MemoryS3;
use sha2::{Digest, Sha256};
use std::sync::Arc;

use super::*;

const MIB: usize = 1024 * 1024;

fn client(prefix: &str) -> (Arc<MemoryS3>, Client) {
    let mem = Arc::new(MemoryS3::new());
    let client = Client::with(mem.clone(), "memory".into(), prefix);
    (mem, client)
}

fn body(len: usize, chunk: usize) -> impl Stream<Item = Result<Vec<u8>, io::Error>> + Unpin {
    let data: Vec<u8> = (0..len).map(|i| (i % 253) as u8).collect();
    let chunks: Vec<Result<Vec<u8>, io::Error>> =
        data.chunks(chunk.max(1)).map(|c| Ok(c.to_vec())).collect();
    futures_util::stream::iter(chunks)
}

#[test]
fn parts_are_five_mib_unless_ten_thousand_would_not_hold_the_cap() {
    assert_eq!(part_size(0), 5 * 1024 * 1024);
    assert_eq!(part_size(4 * 1024 * 1024 * 1024), 5 * 1024 * 1024);
    let big = 100 * 1024 * 1024 * 1024u64;
    let p = part_size(big) as u64;
    assert!(p * MAX_PARTS >= big && p > MIN_PART);
    assert_eq!(part_size(u64::MAX), MAX_PART as usize);
    assert_eq!(MAX_OBJECT, 625 * 1024 * 1024 * 1024);
    assert_eq!(
        MAX_OBJECT / MAX_PART,
        MAX_PARTS,
        "the cap is exactly 10 000 parts"
    );
}

#[tokio::test]
async fn a_small_body_appears_only_on_finish_and_put_new_never_replaces() {
    let (mem, client) = client("pre");
    let mut staged = stage(&client, client.key("a.txt"), body(10, 3), 1 << 20)
        .await
        .expect("stage");
    assert_eq!(staged.size, 10);
    assert!(mem.keys().is_empty(), "nothing visible before finish");
    staged.finish(&client, true).await.expect("finish");
    assert_eq!(mem.keys(), ["pre/a.txt"]);
    let mut again = stage(&client, client.key("a.txt"), body(4, 4), 1 << 20)
        .await
        .expect("stage");
    let err = again.finish(&client, true).await.expect_err("exists");
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(mem.object("pre/a.txt").expect("kept").len(), 10);
    again.finish(&client, false).await.expect("still ready");
    assert_eq!(mem.object("pre/a.txt").expect("replaced").len(), 4);
    let mut replace = stage(&client, client.key("a.txt"), body(4, 4), 1 << 20)
        .await
        .expect("stage");
    replace.finish(&client, false).await.expect("replace");
    assert_eq!(mem.object("pre/a.txt").expect("replaced").len(), 4);
}

#[tokio::test]
async fn a_large_body_goes_multipart_in_order_and_hashes_the_whole() {
    let (mem, client) = client("");
    let len = 11 * MIB + 5;
    let mut staged = stage(&client, client.key("big.bin"), body(len, MIB / 3), 1 << 30)
        .await
        .expect("stage");
    assert_eq!(mem.open_uploads(), 1);
    assert!(mem.keys().is_empty());
    let want: Vec<u8> = (0..len).map(|i| (i % 253) as u8).collect();
    assert_eq!(staged.hash, Sha256::digest(&want).to_vec());
    assert_eq!(staged.header.len(), SNIFF_LEN as usize);
    mem.put_object("big.bin", bytes::Bytes::from("taken"), false)
        .await
        .expect("put");
    let err = staged.finish(&client, true).await.expect_err("exists");
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(mem.open_uploads(), 1, "kept for another finish");
    staged.finish(&client, false).await.expect("complete");
    assert_eq!(mem.open_uploads(), 0);
    assert_eq!(mem.object("big.bin").expect("object"), want);
}

#[tokio::test]
async fn a_dropped_upload_is_aborted_and_an_oversized_body_refused() {
    let (mem, client) = client("");
    let staged = stage(&client, client.key("gone"), body(6 * MIB, MIB), 1 << 30)
        .await
        .expect("stage");
    assert_eq!(mem.open_uploads(), 1);
    drop(staged);
    for _ in 0..100 {
        if mem.open_uploads() == 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(mem.open_uploads(), 0, "aborted in the background");
    let err = stage(
        &client,
        client.key("big"),
        body(6 * MIB, MIB),
        5 * MIB as u64,
    )
    .await
    .err()
    .expect("too large");
    assert_eq!(err.kind(), io::ErrorKind::FileTooLarge);
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mem.open_uploads(), 0);
    assert!(mem.keys().is_empty());
}

#[tokio::test]
async fn copies_and_deletes_go_through_the_client() {
    let (mem, client) = client("p");
    let mut staged = stage(&client, client.key("x"), body(3, 3), 10)
        .await
        .expect("stage");
    staged.finish(&client, false).await.expect("put");
    copy(&client, &client.key("x"), &client.key("y"), 3)
        .await
        .expect("copy");
    assert_eq!(mem.keys(), ["p/x", "p/y"]);
    delete_all(&client, vec![client.key("x"), client.key("absent")])
        .await
        .expect("delete");
    assert_eq!(mem.keys(), ["p/y"]);
    let err = copy(&client, "p/absent", "p/z", 1)
        .await
        .expect_err("missing");
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}
