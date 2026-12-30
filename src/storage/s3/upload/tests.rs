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
    for big in [100u64 << 30, 1 << 40] {
        let p = part_size(big) as u64;
        assert!(p * MAX_PARTS >= big && p > MIN_PART, "{big}");
    }
    assert_eq!(part_size(u64::MAX), MAX_PART as usize);
    assert_eq!(MAX_OBJECT, 5 << 40, "S3's own object limit");
    const {
        assert!(MAX_PART * MAX_PARTS >= MAX_OBJECT);
        assert!(MAX_PART < u32::MAX as u64, "a part fits a 32-bit usize");
    }
}

/// [`MemoryS3`] as a server that loses the answer of the first
/// conditional completion (its replay answering 412), or that does not
/// implement conditional writes (501).
struct Quirky {
    mem: Arc<MemoryS3>,
    no_conditions: bool,
    lost: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl S3Client for Quirky {
    async fn head_bucket(&self) -> byteburrow_s3::Result<()> {
        self.mem.head_bucket().await
    }
    async fn put_object(&self, key: &str, body: Bytes, cond: bool) -> byteburrow_s3::Result<()> {
        if cond && self.no_conditions {
            return Err(byteburrow_s3::Error::service(
                501,
                "NotImplemented",
                "If-None-Match",
            ));
        }
        self.mem.put_object(key, body, cond).await
    }
    async fn get_object(
        &self,
        key: &str,
        range: Option<std::ops::Range<u64>>,
    ) -> byteburrow_s3::Result<byteburrow_s3::GetObject> {
        self.mem.get_object(key, range).await
    }
    async fn head_object(&self, key: &str) -> byteburrow_s3::Result<byteburrow_s3::ObjectMeta> {
        self.mem.head_object(key).await
    }
    async fn delete_object(&self, key: &str) -> byteburrow_s3::Result<()> {
        self.mem.delete_object(key).await
    }
    async fn delete_objects(&self, keys: &[String]) -> byteburrow_s3::Result<()> {
        self.mem.delete_objects(keys).await
    }
    async fn copy_object(&self, from: &str, to: &str, size: u64) -> byteburrow_s3::Result<()> {
        self.mem.copy_object(from, to, size).await
    }
    async fn create_multipart(&self, key: &str) -> byteburrow_s3::Result<String> {
        self.mem.create_multipart(key).await
    }
    async fn upload_part(
        &self,
        key: &str,
        id: &str,
        number: u32,
        body: Bytes,
    ) -> byteburrow_s3::Result<String> {
        self.mem.upload_part(key, id, number, body).await
    }
    async fn upload_part_copy(
        &self,
        key: &str,
        id: &str,
        number: u32,
        from: &str,
        range: std::ops::Range<u64>,
    ) -> byteburrow_s3::Result<String> {
        self.mem
            .upload_part_copy(key, id, number, from, range)
            .await
    }
    async fn complete_multipart(
        &self,
        key: &str,
        id: &str,
        parts: &[CompletedPart],
        cond: bool,
    ) -> byteburrow_s3::Result<()> {
        if cond && self.no_conditions {
            return Err(byteburrow_s3::Error::service(
                501,
                "NotImplemented",
                "If-None-Match",
            ));
        }
        let result = self.mem.complete_multipart(key, id, parts, cond).await;
        if cond && result.is_ok() && !self.lost.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(byteburrow_s3::Error::service(
                412,
                "PreconditionFailed",
                "replayed",
            ));
        }
        result
    }
    async fn abort_multipart(&self, key: &str, id: &str) -> byteburrow_s3::Result<()> {
        self.mem.abort_multipart(key, id).await
    }
    async fn list_objects_v2(
        &self,
        request: byteburrow_s3::ListRequest<'_>,
    ) -> byteburrow_s3::Result<byteburrow_s3::ListPage> {
        self.mem.list_objects_v2(request).await
    }
}

fn quirky(no_conditions: bool) -> (Arc<MemoryS3>, Client) {
    let mem = Arc::new(MemoryS3::new());
    let s3 = Arc::new(Quirky {
        mem: mem.clone(),
        no_conditions,
        lost: Default::default(),
    });
    (mem, Client::with(s3, "quirky".into(), ""))
}

#[tokio::test]
async fn a_new_file_survives_a_lost_completion_answer() {
    let (mem, client) = quirky(false);
    let len = 6 * MIB + 1;
    let mut staged = stage(&client, client.key("new"), body(len, MIB), 1 << 30)
        .await
        .expect("stage");
    staged
        .commit(&client, false)
        .await
        .expect("completed by the first try");
    assert_eq!(mem.object("new").expect("object").len(), len);
    assert_eq!(mem.open_uploads(), 0);
}

#[tokio::test]
async fn a_server_without_conditional_writes_still_takes_new_files() {
    let (mem, client) = quirky(true);
    let mut small = stage(&client, client.key("s"), body(3, 3), 1 << 30)
        .await
        .expect("stage");
    small
        .commit(&client, false)
        .await
        .expect("put without If-None-Match");
    let mut large = stage(&client, client.key("l"), body(6 * MIB, MIB), 1 << 30)
        .await
        .expect("stage");
    large
        .commit(&client, false)
        .await
        .expect("complete without it");
    assert_eq!(mem.keys(), ["l", "s"]);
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

#[tokio::test]
async fn an_upload_aborted_on_the_server_fails_even_over_an_object_of_its_size() {
    let (mem, client) = client("");
    let len = 6 * MIB;
    let mut staged = stage(&client, client.key("k"), body(len, MIB), 1 << 30)
        .await
        .expect("stage");
    let Pending::Multipart(upload) = &staged.pending else {
        panic!("multipart");
    };
    let id = upload.id.clone().expect("open upload");
    mem.abort_multipart("k", &id).await.expect("abort");
    mem.put_object("k", bytes::Bytes::from(vec![0u8; len]), false)
        .await
        .expect("an older object of the same size");
    let err = staged
        .commit(&client, true)
        .await
        .expect_err("never completed");
    assert_eq!(err.kind(), io::ErrorKind::NotFound, "{err}");
    assert_eq!(mem.object("k").expect("kept"), vec![0u8; len]);
}
