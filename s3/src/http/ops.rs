//! The S3 operations as HTTP requests.

use async_trait::async_trait;
use base64::Engine;
use bytes::Bytes;
use http::Method;
use md5::{Digest, Md5};
use std::ops::Range;
use std::time::SystemTime;

use super::{
    Call, HttpS3, content_length, error_in_ok, header, last_modified, range_total, read_body,
    stream,
};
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
        if keys.is_empty() {
            return Ok(());
        }
        let body = xml_body(&Delete::quiet(keys))?;
        let md5 = base64::engine::general_purpose::STANDARD.encode(Md5::digest(&body));
        let call = Call::new(Method::POST, None)
            .query("delete", "")
            .header("content-md5", md5)
            .header("content-type", "application/xml")
            .body(body);
        let (_, answer) = self.send_read(call).await?;
        let result: DeleteResult = parse(&answer, "DeleteObjects")?;
        match result.errors.into_iter().find(|e| e.code != "NoSuchKey") {
            Some(e) => Err(Error::service(
                500,
                &e.code,
                format!("{}: {}", e.key, e.message),
            )),
            None => Ok(()),
        }
    }

    async fn copy_object(&self, from: &str, to: &str) -> Result<()> {
        let call =
            Call::new(Method::PUT, Some(to)).header("x-amz-copy-source", self.copy_source(from));
        let (_, body) = self.send_read(call).await?;
        error_in_ok(&body)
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
            .header("x-amz-copy-source-range", range_header(&range));
        let (_, body) = self.send_read(call).await?;
        error_in_ok(&body)?;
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
        let (_, body) = self.send_read(call).await?;
        error_in_ok(&body)
    }

    async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<()> {
        let call = Call::new(Method::DELETE, Some(key)).query("uploadId", upload_id);
        self.send_read(call).await.map(drop)
    }

    async fn list_objects_v2(&self, request: ListRequest<'_>) -> Result<ListPage> {
        let mut call = Call::new(Method::GET, None)
            .query("list-type", "2")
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
        let result: xml::ListBucketResult = parse(&body, "ListObjectsV2")?;
        let objects = result
            .contents
            .into_iter()
            .map(|o| {
                Ok(ObjectMeta {
                    last_modified: parse_time(&o.last_modified)?,
                    key: o.key,
                    size: o.size,
                })
            })
            .collect::<Result<_>>()?;
        Ok(ListPage {
            objects,
            common_prefixes: result
                .common_prefixes
                .into_iter()
                .map(|p| p.prefix)
                .collect(),
            next_token: result
                .next_continuation_token
                .filter(|_| result.is_truncated),
        })
    }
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
}
