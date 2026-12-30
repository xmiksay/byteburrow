//! The S3 XML bodies ByteBurrow sends and reads (quick-xml + serde). Both
//! directions are plain data, so the S3 API export (#98) can write the
//! answers with the same types. Unknown elements are ignored.

use serde::{Deserialize, Serialize};

const NS: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

/// `<Error>`: any S3 error answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename = "Error", rename_all = "PascalCase")]
pub struct ErrorBody {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
}

/// `<ListBucketResult>` of `ListObjectsV2`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename = "ListBucketResult", rename_all = "PascalCase")]
pub struct ListBucketResult {
    /// `url` when the keys and prefixes below are URL-encoded (asked with
    /// `encoding-type=url`, so that no XML whitespace handling touches them).
    #[serde(default)]
    pub encoding_type: Option<String>,
    #[serde(default)]
    pub is_truncated: bool,
    #[serde(default)]
    pub next_continuation_token: Option<String>,
    #[serde(default)]
    pub contents: Vec<ListObject>,
    #[serde(default)]
    pub common_prefixes: Vec<CommonPrefix>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ListObject {
    pub key: String,
    /// ISO 8601, e.g. `2026-12-30T10:00:00.000Z`.
    pub last_modified: String,
    pub size: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CommonPrefix {
    pub prefix: String,
}

/// `<InitiateMultipartUploadResult>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename = "InitiateMultipartUploadResult", rename_all = "PascalCase")]
pub struct InitiateMultipartUploadResult {
    pub upload_id: String,
}

/// `<CopyObjectResult>` / `<CopyPartResult>`: the new ETag.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CopyResult {
    #[serde(rename = "ETag")]
    pub etag: String,
}

/// `<CompleteMultipartUpload>` (request).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename = "CompleteMultipartUpload")]
pub struct CompleteMultipartUpload {
    #[serde(rename = "@xmlns", default)]
    pub xmlns: String,
    #[serde(rename = "Part", default)]
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    #[serde(rename = "PartNumber")]
    pub number: u32,
    #[serde(rename = "ETag")]
    pub etag: String,
}

/// `<Delete>` (request of `DeleteObjects`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename = "Delete", rename_all = "PascalCase")]
pub struct Delete {
    #[serde(rename = "@xmlns", default)]
    pub xmlns: String,
    pub quiet: bool,
    #[serde(rename = "Object", default)]
    pub objects: Vec<ObjectId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ObjectId {
    pub key: String,
}

/// `<DeleteResult>`: the keys that failed (quiet mode lists only those).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename = "DeleteResult")]
pub struct DeleteResult {
    #[serde(rename = "Error", default)]
    pub errors: Vec<DeleteError>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DeleteError {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
}

impl CompleteMultipartUpload {
    pub fn new(parts: Vec<Part>) -> Self {
        Self {
            xmlns: NS.into(),
            parts,
        }
    }
}

impl Delete {
    pub fn quiet(keys: &[String]) -> Self {
        Self {
            xmlns: NS.into(),
            quiet: true,
            objects: keys.iter().map(|k| ObjectId { key: k.clone() }).collect(),
        }
    }
}

pub fn to_string<T: Serialize>(value: &T) -> Result<String, quick_xml::SeError> {
    quick_xml::se::to_string(value)
}

pub fn from_slice<'de, T: Deserialize<'de>>(body: &'de [u8]) -> Result<T, quick_xml::DeError> {
    let text = std::str::from_utf8(body).map_err(|e| quick_xml::DeError::Custom(e.to_string()))?;
    quick_xml::de::from_str(text)
}

/// The name of the root element (after the prolog), e.g. `Error` for an
/// error answer S3 sends with status 200 (`CopyObject`, `UploadPartCopy`,
/// `CompleteMultipartUpload`).
pub fn root_name(body: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(body).ok()?;
    let mut rest = text.trim_start();
    loop {
        if let Some(after) = rest.strip_prefix("<?") {
            rest = after.split_once("?>")?.1.trim_start();
        } else if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.split_once("-->")?.1.trim_start();
        } else {
            break;
        }
    }
    let tag = rest.strip_prefix('<')?;
    let end = tag.find(|c: char| c.is_whitespace() || c == '>' || c == '/')?;
    Some(&tag[..end])
}

#[cfg(test)]
mod tests;
