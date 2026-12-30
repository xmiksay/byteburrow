use super::*;

/// A scratch directory on disk under `target/` (never the RAM-backed /tmp).
fn scratch(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-scratch")
        .join(format!("bb_chunk_dir_{tag}_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// `dir` is empty within a second: the part guard removes its file off the
/// async worker (`spawn_blocking`).
async fn assert_empty_soon(dir: &Path) {
    for _ in 0..50 {
        if std::fs::read_dir(dir).expect("read").count() == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("{} still holds a part file", dir.display());
}

#[test]
fn ids_and_chunk_names_are_strict() {
    assert!(valid_id("d41d8cd98f00b204e9800998ecf8427e"));
    assert!(valid_id("web-file-upload-12_ab"));
    for bad in ["", "..", "a/b", "a.b", "a b", &"x".repeat(101)] {
        assert!(!valid_id(bad), "{bad:?}");
    }
    for good in ["000001", "7", "10000", "0000010000"] {
        assert!(valid_chunk(good), "{good:?}");
    }
    for bad in [
        "",
        ".file",
        "1a",
        "-1",
        "0",
        "000000",
        "10001",
        "12345678901",
    ] {
        assert!(!valid_chunk(bad), "{bad:?}");
    }
}

fn chunk(number: u64) -> Chunk {
    Chunk {
        number,
        name: number.to_string(),
        size: 1,
        modified: SystemTime::UNIX_EPOCH,
        path: PathBuf::new(),
    }
}

#[test]
fn a_full_upload_admits_only_resent_chunks() {
    let full: Vec<Chunk> = (1..=MAX_CHUNKS).map(chunk).collect();
    assert!(admits(&full, 1), "a re-sent chunk replaces its file");
    assert!(admits(&full, MAX_CHUNKS));
    let mut respelled = full;
    respelled.push(Chunk {
        name: "01".into(),
        ..chunk(1)
    });
    assert!(!admits(&respelled, 2), "10000 other chunks are stored");
    let almost: Vec<Chunk> = (1..MAX_CHUNKS).map(chunk).collect();
    assert!(admits(&almost, MAX_CHUNKS));
}

#[test]
fn spellings_are_the_zero_paddings() {
    let s: Vec<String> = spellings(12345).collect();
    assert_eq!(
        s,
        [
            "12345",
            "012345",
            "0012345",
            "00012345",
            "000012345",
            "0000012345"
        ]
    );
    assert_eq!(spellings(1).count(), MAX_CHUNK_NAME);
    assert!(spellings(MAX_CHUNKS).all(|n| valid_chunk(&n)));
}

#[test]
fn upload_dirs_are_temp_named() {
    let s = storage::Model {
        id: Uuid::from_u128(1),
        name: "s".into(),
        description: None,
        path: "/srv/s".into(),
        default_user: Uuid::from_u128(1),
        default_group: Uuid::from_u128(1),
        ignore_patterns: String::new(),
        ..Default::default()
    };
    let dir = dir_in(&s, Uuid::from_u128(2), "abc");
    let name = dir
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    assert!(crate::storage::is_temp_name(&name), "{name}");
    assert_eq!(dir.parent(), Some(Path::new("/srv/s")));
}

#[tokio::test]
async fn chunks_are_written_listed_in_order_and_concatenated() {
    let dir = scratch("concat");
    for (name, data) in [("000002", "world"), ("000001", "hello "), ("000010", "!")] {
        let n = write_chunk(&dir, name, Body::from(data), 100)
            .await
            .expect("write");
        assert_eq!(n, data.len() as u64);
    }
    // A leftover part file and foreign names are not chunks.
    std::fs::write(dir.join(".000003.part-x"), b"junk").expect("part");
    std::fs::write(dir.join(TOTAL_LENGTH), b"12").expect("total");
    let listed = chunks(&dir).await.expect("list");
    let names: Vec<&str> = listed.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["000001", "000002", "000010"]);
    assert_eq!(total(&dir).await, Some(12));

    let paths = listed.into_iter().map(|c| c.path).collect();
    let frames: Vec<Bytes> = concat(paths, 12).try_collect().await.expect("read");
    assert!(frames.iter().all(|f| f.len() <= READ_CHUNK));
    assert_eq!(frames.concat(), b"hello world!");
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[tokio::test]
async fn an_oversized_chunk_is_refused_and_leaves_nothing() {
    let dir = scratch("limit");
    let err = write_chunk(&dir, "000001", Body::from("0123456789"), 9)
        .await
        .expect_err("over limit");
    assert_eq!(err.kind(), io::ErrorKind::FileTooLarge);
    assert_empty_soon(&dir).await;
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[tokio::test]
async fn assembly_streams_large_chunks_in_bounded_frames() {
    // 3 × 1 MiB chunks: the stream never yields more than READ_CHUNK at once.
    let dir = scratch("frames");
    let chunk = vec![7u8; 1024 * 1024];
    let mut paths = Vec::new();
    for i in 1..=3 {
        let p = dir.join(format!("{i}"));
        std::fs::write(&p, &chunk).expect("chunk");
        paths.push(p);
    }
    let mut stream = concat(paths, 3 * 1024 * 1024);
    let (mut total, mut largest) = (0usize, 0usize);
    while let Some(frame) = stream.next().await {
        let frame = frame.expect("frame");
        total += frame.len();
        largest = largest.max(frame.len());
    }
    assert_eq!(total, 3 * 1024 * 1024);
    assert!(largest <= READ_CHUNK, "largest frame {largest}");
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[tokio::test]
async fn assembly_fails_when_the_chunks_changed_size() {
    let dir = scratch("changed");
    let p = dir.join("1");
    std::fs::write(&p, b"hello").expect("chunk");
    for expected in [4, 6] {
        let result: io::Result<Vec<Bytes>> = concat(vec![p.clone()], expected).try_collect().await;
        let err = result.expect_err("size differs");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{expected}");
    }
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[tokio::test]
async fn a_dropped_chunk_write_leaves_no_part_file() {
    let dir = scratch("dropped");
    // A body that yields one frame and then never ends: the write is
    // cancelled mid-chunk, as when the phone loses its connection.
    let body = Body::from_stream(
        futures_util::stream::iter([Ok::<_, io::Error>(Bytes::from_static(b"abc"))])
            .chain(futures_util::stream::pending()),
    );
    let write = write_chunk(&dir, "000001", body, 100);
    let timed_out = tokio::time::timeout(std::time::Duration::from_millis(200), write).await;
    assert!(timed_out.is_err(), "the body never ends");
    assert_empty_soon(&dir).await;
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[tokio::test]
async fn a_chunk_resent_under_another_spelling_replaces_the_first() {
    let dir = scratch("respell");
    write_chunk(&dir, "000001", Body::from("old"), 100)
        .await
        .expect("write");
    write_chunk(&dir, "2", Body::from("b"), 100)
        .await
        .expect("write");
    write_chunk(&dir, "1", Body::from("new"), 100)
        .await
        .expect("rewrite");
    let listed = chunks(&dir).await.expect("list");
    let names: Vec<&str> = listed.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["1", "2"]);
    let paths = listed.into_iter().map(|c| c.path).collect();
    let frames: Vec<Bytes> = concat(paths, 4).try_collect().await.expect("read");
    assert_eq!(frames.concat(), b"newb");
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[tokio::test]
async fn touch_refreshes_the_directory_mtime() {
    let dir = scratch("touch");
    let old = SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
    std::fs::File::open(&dir)
        .expect("open")
        .set_modified(old)
        .expect("age");
    assert!(is_stale(
        std::fs::metadata(&dir)
            .expect("meta")
            .modified()
            .expect("mtime"),
        SystemTime::now()
    ));
    touch(&dir).await.expect("touch");
    let mtime = std::fs::metadata(&dir)
        .expect("meta")
        .modified()
        .expect("mtime");
    assert!(!is_stale(mtime, SystemTime::now()));
    std::fs::remove_dir_all(&dir).expect("cleanup");
}
