//! Operations built from the [`S3Client`] primitives: whole listings,
//! batched deletes and copies of any size.

use bytes::Bytes;
use futures_util::StreamExt;

use crate::{ByteStream, CompletedPart, Error, ListRequest, ObjectMeta, Result, S3Client};

/// The largest object one `CopyObject` copies (S3's limit); larger ones
/// are copied part by part with `UploadPartCopy`.
pub const MAX_COPY_OBJECT: u64 = 5 * 1024 * 1024 * 1024;
/// Part size of a multipart copy: 10 000 of them cover 10 TiB.
const COPY_PART: u64 = 1024 * 1024 * 1024;
const MAX_PARTS: u64 = 10_000;
/// Keys per `DeleteObjects` (S3's limit).
const DELETE_BATCH: usize = 1000;

/// Every object whose key starts with `prefix`, all pages.
pub async fn list_all(client: &dyn S3Client, prefix: &str) -> Result<Vec<ObjectMeta>> {
    let mut out = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let page = client
            .list_objects_v2(ListRequest {
                prefix,
                delimiter: None,
                continuation_token: token.as_deref(),
                max_keys: None,
            })
            .await?;
        out.extend(page.objects);
        match next_token(token.as_deref(), page.next_token)? {
            Some(next) => token = Some(next),
            None => return Ok(out),
        }
    }
}

/// The "directories" directly under `prefix` (which ends in `/` or is
/// empty): each common prefix's last segment, without the `/`.
pub async fn list_dirs(client: &dyn S3Client, prefix: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let page = client
            .list_objects_v2(ListRequest {
                prefix,
                delimiter: Some("/"),
                continuation_token: token.as_deref(),
                max_keys: None,
            })
            .await?;
        out.extend(page.common_prefixes.iter().filter_map(|p| {
            let name = p.strip_prefix(prefix)?.strip_suffix('/')?;
            (!name.is_empty()).then(|| name.to_string())
        }));
        match next_token(token.as_deref(), page.next_token)? {
            Some(next) => token = Some(next),
            None => return Ok(out),
        }
    }
}

/// The token for a listing's next page: a server that sends back the
/// token it was just given would make the listing loop forever.
fn next_token(sent: Option<&str>, next: Option<String>) -> Result<Option<String>> {
    match next {
        Some(next) if sent == Some(next.as_str()) => Err(Error::transport(
            "S3 listing repeated its continuation token",
        )),
        next => Ok(next),
    }
}

/// Delete `keys` (absent ones are fine), [`DELETE_BATCH`] per request.
pub async fn delete_many(client: &dyn S3Client, keys: &[String]) -> Result<()> {
    for batch in keys.chunks(DELETE_BATCH) {
        client.delete_objects(batch).await?;
    }
    Ok(())
}

/// Copy object `from` to `to` (server side), whatever its size (asked
/// with a `HeadObject` first; [`copy_sized`] when it is known).
pub async fn copy(client: &dyn S3Client, from: &str, to: &str) -> Result<()> {
    let size = client.head_object(from).await?.size;
    copy_sized(client, from, to, size).await
}

/// Copy object `from`, of `size` bytes, to `to` (server side): one
/// `CopyObject` up to [`MAX_COPY_OBJECT`], a multipart copy above.
pub async fn copy_sized(client: &dyn S3Client, from: &str, to: &str, size: u64) -> Result<()> {
    if size <= MAX_COPY_OBJECT {
        return client.copy_object(from, to, size).await;
    }
    copy_in_parts(client, from, to, size, copy_part(size)).await
}

fn copy_part(size: u64) -> u64 {
    size.div_ceil(MAX_PARTS).max(COPY_PART)
}

/// A multipart copy of the `size` bytes of `from`, `part` bytes per part;
/// aborted when a part fails.
pub(crate) async fn copy_in_parts(
    client: &dyn S3Client,
    from: &str,
    to: &str,
    size: u64,
    part: u64,
) -> Result<()> {
    let upload_id = client.create_multipart(to).await?;
    let copied = async {
        let mut parts = Vec::new();
        let mut start = 0;
        while start < size {
            let end = (start + part).min(size);
            let number = parts.len() as u32 + 1;
            let etag = client
                .upload_part_copy(to, &upload_id, number, from, start..end)
                .await?;
            parts.push(CompletedPart {
                number,
                etag,
                size: end - start,
            });
            start = end;
        }
        client
            .complete_multipart(to, &upload_id, &parts, false)
            .await
    }
    .await;
    if copied.is_err()
        && let Err(e) = client.abort_multipart(to, &upload_id).await
    {
        tracing::warn!(error = %e, "Aborting a failed S3 multipart copy failed");
    }
    copied
}

/// A whole body in memory.
pub async fn collect(mut body: ByteStream) -> Result<Bytes> {
    let mut out = bytes::BytesMut::new();
    while let Some(chunk) = body.next().await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out.freeze())
}

#[cfg(test)]
mod tests {
    #[test]
    fn copy_parts_are_a_gib_until_ten_thousand_would_not_hold_the_object() {
        let gib = 1024 * 1024 * 1024;
        assert_eq!(super::copy_part(6 * gib), gib);
        assert_eq!(super::copy_part(20_000 * gib), 2 * gib);
    }

    #[test]
    fn a_repeated_continuation_token_ends_the_listing_with_an_error() {
        use super::next_token;
        assert_eq!(next_token(None, None), Ok(None));
        assert_eq!(next_token(None, Some("a".into())), Ok(Some("a".into())));
        assert_eq!(
            next_token(Some("a"), Some("b".into())),
            Ok(Some("b".into()))
        );
        assert_eq!(next_token(Some("a"), None), Ok(None));
        let err = next_token(Some("a"), Some("a".into())).expect_err("loop");
        assert_eq!(err.status(), None, "{err}");
    }
}
