//! The S3 operations as HTTP requests.

use async_trait::async_trait;
use base64::Engine;
use bytes::Bytes;
use http::Method;
use md5::{Digest, Md5};
use std::ops::Range;
use std::time::SystemTime;

use super::{Call, HttpS3, content_length, header, last_modified, range_total, read_body, stream};
use crate::xml::{self, CompleteMultipartUpload, CopyResult, Delete, DeleteResult, Part};
use crate::{CompletedPart, Error, GetObject, ListPage, ListRequest, ObjectMeta, Result, S3Client};

fn xml_body<T: serde::Serialize>(value: &T) -> Result<Bytes> {
    xml::to_string(value)
        .map(Bytes::from)
        .map_err(|e| Error::transport(format!("S3 request XML: {e}")))
}

fn parse<'de, T: serde::Deserialize<'de>>(body: &'de [u8], what: &str) -> Result<T> {
    xml::from_slice(body).map_err(|e| Error::transport(format!("S3 {what} answer: {e}")))
}

/// `bytes=a-b` of `range` (not empty).
fn range_header(range: &Range<u64>) -> String {
    format!("bytes={}-{}", range.start, range.end.saturating_sub(1))
}

fn parse_time(value: &str) -> Result<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(SystemTime::from)
        .map_err(|_| Error::transport(format!("S3 listing with a bad LastModified: {value}")))
}

#[async_trait]
impl S3Client for HttpS3 {
    async fn head_bucket(&self) -> Result<()> {
        self.send_read(Call::new(Method::HEAD, None))
            .await
            .map(drop)
    }

    async fn put_object(&self, key: &str, body: Bytes, if_none_match: bool) -> Result<()> {
        let mut call = Call::new(Method::PUT, Some(key)).body(body);
        if if_none_match {
            call = call.header("if-none-match", "*");
        }
        self.send_read(call).await.map(drop)
    }

    async fn get_object(&self, key: &str, range: Option<Range<u64>>) -> Result<GetObject> {
        let mut call = Call::new(Method::GET, Some(key));
        if let Some(range) = &range {
            call = call.header("range", range_header(range));
        }
        let response = self.send(call).await?;
        let headers = response.headers();
        let size = match response.status() {
            http::StatusCode::PARTIAL_CONTENT => range_total(header(headers, "content-range")?)
                .ok_or_else(|| Error::transport("S3 answer with a bad Content-Range"))?,
            // The whole object although a range was asked: its bytes would
            // be served as the range's.
            _ if range.is_some() => return Err(Error::transport("S3 ignored the Range")),
            _ => content_length(headers)?,
        };
        let last_modified = last_modified(headers)?;
        Ok(GetObject {
            size,
            last_modified,
            body: stream(response.into_body()),
        })
    }

    async fn head_object(&self, key: &str) -> Result<ObjectMeta> {
        let (headers, _) = self.send_read(Call::new(Method::HEAD, Some(key))).await?;
        Ok(ObjectMeta {
            key: key.to_string(),
            size: content_length(&headers)?,
            last_modified: last_modified(&headers)?,
        })
    }

    async fn delete_object(&self, key: &str) -> Result<()> {
        match self.send_read(Call::new(Method::DELETE, Some(key))).await {
            Err(e) if e.is_not_found() && e.code() != "NoSuchBucket" => Ok(()),
            other => other.map(drop),
        }
    }

    async fn delete_objects(&self, keys: &[String]) -> Result<()> {
        // A key XML 1.0 cannot carry (a control character, even as a
        // reference) goes alone, in the URL.
        let (batch, alone): (Vec<&String>, Vec<&String>) =
            keys.iter().partition(|k| xml::xml_safe(k));
        for key in alone {
            self.delete_object(key).await?;
        }
        if batch.is_empty() {
            return Ok(());
        }
        let body = Bytes::from(Delete::quiet(batch.iter().map(|k| k.as_str())).to_xml());
        let md5 = base64::engine::general_purpose::STANDARD.encode(Md5::digest(&body));
        let call = Call::new(Method::POST, None)
            .query("delete", "")
            .header("content-md5", md5)
            .header("content-type", "application/xml")
            .body(body);
        let (_, answer) = self.send_read(call).await?;
        let result: DeleteResult = parse(&answer, "DeleteObjects")?;
        result.into_result()
    }

    async fn copy_object(&self, from: &str, to: &str, size: u64) -> Result<()> {
        let call = Call::new(Method::PUT, Some(to))
            .header("x-amz-copy-source", self.copy_source(from))
            .copying(size);
        self.send_read(call).await.map(drop)
    }

    async fn create_multipart(&self, key: &str) -> Result<String> {
        let call = Call::new(Method::POST, Some(key)).query("uploads", "");
        let (_, body) = self.send_read(call).await?;
        let result: xml::InitiateMultipartUploadResult = parse(&body, "CreateMultipartUpload")?;
        Ok(result.upload_id)
    }

    async fn upload_part(
        &self,
        key: &str,
        upload_id: &str,
        number: u32,
        body: Bytes,
    ) -> Result<String> {
        let call = Call::new(Method::PUT, Some(key))
            .query("partNumber", number.to_string())
            .query("uploadId", upload_id)
            .body(body);
        let response = self.send(call).await?;
        let etag = header(response.headers(), "etag")?.to_string();
        read_body(response).await?;
        Ok(etag)
    }

    async fn upload_part_copy(
        &self,
        key: &str,
        upload_id: &str,
        number: u32,
        from: &str,
        range: Range<u64>,
    ) -> Result<String> {
        let call = Call::new(Method::PUT, Some(key))
            .query("partNumber", number.to_string())
            .query("uploadId", upload_id)
            .header("x-amz-copy-source", self.copy_source(from))
            .header("x-amz-copy-source-range", range_header(&range))
            .copying(range.end.saturating_sub(range.start));
        let (_, body) = self.send_read(call).await?;
        let result: CopyResult = parse(&body, "UploadPartCopy")?;
        Ok(result.etag)
    }

    async fn complete_multipart(
        &self,
        key: &str,
        upload_id: &str,
        parts: &[CompletedPart],
        if_none_match: bool,
    ) -> Result<()> {
        let total: u64 = parts.iter().map(|p| p.size).sum();
        let parts = parts
            .iter()
            .map(|p| Part {
                number: p.number,
                etag: p.etag.clone(),
            })
            .collect();
        let mut call = Call::new(Method::POST, Some(key))
            .query("uploadId", upload_id)
            .header("content-type", "application/xml")
            .body(xml_body(&CompleteMultipartUpload::new(parts))?);
        if if_none_match {
            call = call.header("if-none-match", "*");
        }
        match self.send_read_retried(call).await {
            // A retry after the completion's answer was lost: the upload is
            // gone because it became the object — the object of its size
            // (core checks the same).
            (Err(e), true)
                if e.code() == "NoSuchUpload"
                    && self.head_object(key).await.is_ok_and(|m| m.size == total) =>
            {
                tracing::debug!(key, "S3 multipart upload completed by an earlier attempt");
                Ok(())
            }
            (result, _) => result.map(drop),
        }
    }

    async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<()> {
        let call = Call::new(Method::DELETE, Some(key)).query("uploadId", upload_id);
        self.send_read(call).await.map(drop)
    }

    async fn list_objects_v2(&self, request: ListRequest<'_>) -> Result<ListPage> {
        // URL-encoded keys: an XML text's leading or trailing whitespace
        // (a key ending in a space) would not survive the XML reader.
        let mut call = Call::new(Method::GET, None)
            .query("list-type", "2")
            .query("encoding-type", "url")
            .query("prefix", request.prefix);
        if let Some(delimiter) = request.delimiter {
            call = call.query("delimiter", delimiter);
        }
        if let Some(token) = request.continuation_token {
            call = call.query("continuation-token", token);
        }
        if let Some(max) = request.max_keys {
            call = call.query("max-keys", max.to_string());
        }
        let (_, body) = self.send_read(call).await?;
        list_page(parse(&body, "ListObjectsV2")?)
    }
}

/// A listing answer as a [`ListPage`], its keys URL-decoded when encoded.
fn list_page(result: xml::ListBucketResult) -> Result<ListPage> {
    let encoded = result.encoding_type.as_deref() == Some("url");
    let name = |value: String| match encoded {
        true => url_decode(&value),
        false => Ok(value),
    };
    let objects = result
        .contents
        .into_iter()
        .map(|o| {
            Ok(ObjectMeta {
                last_modified: parse_time(&o.last_modified)?,
                key: name(o.key)?,
                size: o.size,
            })
        })
        .collect::<Result<_>>()?;
    let common_prefixes = result
        .common_prefixes
        .into_iter()
        .map(|p| name(p.prefix))
        .collect::<Result<_>>()?;
    let next_token = match (result.is_truncated, result.next_continuation_token) {
        (true, None) => {
            return Err(Error::transport(
                "S3 listing truncated without a continuation token",
            ));
        }
        (truncated, token) => token.filter(|_| truncated),
    };
    Ok(ListPage {
        objects,
        common_prefixes,
        next_token,
    })
}

/// A key of an `encoding-type=url` listing: `+` is a space (AWS, MinIO), a
/// literal `+` comes as `%2B`.
fn url_decode(value: &str) -> Result<String> {
    percent_encoding::percent_decode_str(&value.replace('+', " "))
        .decode_utf8()
        .map(|s| s.into_owned())
        .map_err(|_| Error::transport(format!("S3 listing with a bad encoded key: {value}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_inclusive_and_listing_times_parse() {
        assert_eq!(range_header(&(0..10)), "bytes=0-9");
        assert_eq!(range_header(&(5..6)), "bytes=5-5");
        assert!(parse_time("2026-12-30T10:00:00.000Z").is_ok());
        assert!(parse_time("yesterday").is_err());
    }

    #[test]
    fn listing_keys_are_url_decoded() {
        assert_eq!(url_decode("a+b/c%2Bd%25%20e").expect("key"), "a b/c+d% e");
        assert_eq!(url_decode("%09lead%0D").expect("key"), "\tlead\r");
        assert!(url_decode("%FF").is_err());
    }

    fn page(xml: &str) -> Result<ListPage> {
        list_page(xml::from_slice(xml.as_bytes()).expect("listing XML"))
    }

    #[test]
    fn listing_pages_decode_keys_and_need_a_token_when_truncated() {
        let got = page(
            "<ListBucketResult><EncodingType>url</EncodingType><IsTruncated>true</IsTruncated>\
             <NextContinuationToken>t+1</NextContinuationToken>\
             <Contents><Key>a/+lead</Key><LastModified>2026-12-30T10:00:00.000Z</LastModified>\
             <Size>3</Size></Contents><CommonPrefixes><Prefix>a/dir%20/</Prefix></CommonPrefixes>\
             </ListBucketResult>",
        )
        .expect("page");
        assert_eq!(got.objects[0].key, "a/ lead");
        assert_eq!(got.common_prefixes, ["a/dir /"]);
        assert_eq!(
            got.next_token.as_deref(),
            Some("t+1"),
            "tokens are not encoded"
        );
        let raw = page(
            "<ListBucketResult><Contents><Key>a+b%</Key>\
             <LastModified>2026-12-30T10:00:00.000Z</LastModified><Size>1</Size></Contents>\
             <NextContinuationToken>stale</NextContinuationToken></ListBucketResult>",
        )
        .expect("page");
        assert_eq!(raw.objects[0].key, "a+b%", "not encoded: kept");
        assert_eq!(raw.next_token, None, "not truncated");
        let err = page("<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>")
            .expect_err("no token");
        assert!(err.to_string().contains("continuation token"), "{err}");
    }
}
