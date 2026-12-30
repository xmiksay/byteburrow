use super::*;

#[tokio::test]
async fn write_hashed_streams_chunks_and_hashes_them() {
    let dir = std::env::temp_dir().join(format!("bb_write_hashed_{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).await.unwrap();
    let tmp = dir.join("t");
    let chunks = || -> Vec<Result<&[u8], io::Error>> { vec![Ok(b"hello "), Ok(b"world")] };
    let hash = write_hashed(&tmp, futures_util::stream::iter(chunks()), 11)
        .await
        .unwrap();
    assert_eq!(hash, Sha256::digest(b"hello world").to_vec());
    assert_eq!(fs::read(&tmp).await.unwrap(), b"hello world");
    // A failing body surfaces as an io error.
    let bad: Vec<Result<&[u8], io::Error>> = vec![Err(io::Error::other("client gone"))];
    assert!(
        write_hashed(&dir.join("u"), futures_util::stream::iter(bad), 11)
            .await
            .is_err()
    );
    // One byte over the cap is refused as too large.
    let err = write_hashed(&dir.join("v"), futures_util::stream::iter(chunks()), 10)
        .await
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::FileTooLarge);
    fs::remove_dir_all(&dir).await.unwrap();
}
