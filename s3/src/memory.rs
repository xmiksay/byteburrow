//! An in-memory [`S3Client`] (feature `memory`): one bucket in a map, with
//! S3's semantics for what ByteBurrow relies on — conditional writes,
//! ranges, multipart uploads invisible until completed (at least one part,
//! listed in ascending order, each but the last at least 5 MiB), paginated
//! listings with delimiters. The contract suite holds it to the same
//! behaviour as the HTTP client against a real S3 implementation.

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use crate::{
    ByteStream, CompletedPart, Error, GetObject, ListPage, ListRequest, ObjectMeta, Result,
    S3Client,
};

#[derive(Clone)]
struct Object {
    data: Bytes,
    modified: SystemTime,
}

struct Upload {
    key: String,
    parts: BTreeMap<u32, (String, Bytes)>,
}

#[derive(Default)]
struct State {
    objects: BTreeMap<String, Object>,
    uploads: HashMap<String, Upload>,
    next_id: u64,
}

/// One bucket in memory.
#[derive(Default)]
pub struct MemoryS3 {
    state: Mutex<State>,
}

/// S3's smallest part but the last.
const MIN_PART: u64 = 5 * 1024 * 1024;
/// S3's highest part number.
const MAX_PART_NUMBER: u32 = 10_000;

fn no_such_key() -> Error {
    Error::service(404, "NoSuchKey", "The specified key does not exist.")
}

fn no_such_upload() -> Error {
    Error::service(404, "NoSuchUpload", "The specified upload does not exist.")
}

fn precondition_failed() -> Error {
    Error::service(412, "PreconditionFailed", "An object exists at the key.")
}

impl MemoryS3 {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every key, sorted.
    pub fn keys(&self) -> Vec<String> {
        self.state().objects.keys().cloned().collect()
    }

    /// The bytes at `key`, if any.
    pub fn object(&self, key: &str) -> Option<Bytes> {
        self.state().objects.get(key).map(|o| o.data.clone())
    }

    /// Multipart uploads neither completed nor aborted.
    pub fn open_uploads(&self) -> usize {
        self.state().uploads.len()
    }

    fn store(&self, key: &str, data: Bytes, if_none_match: bool) -> Result<()> {
        let mut state = self.state();
        if if_none_match && state.objects.contains_key(key) {
            return Err(precondition_failed());
        }
        let modified = SystemTime::now();
        state
            .objects
            .insert(key.to_string(), Object { data, modified });
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Object> {
        self.state()
            .objects
            .get(key)
            .cloned()
            .ok_or_else(no_such_key)
    }
}

fn invalid_range() -> Error {
    Error::service(
        416,
        "InvalidRange",
        "The requested range is not satisfiable.",
    )
}

/// The bytes of a `GetObject` range: like S3, an end past the object is
/// clamped to it, only a start at or past the end is unsatisfiable.
fn read_range(data: &Bytes, range: &Range<u64>) -> Result<Bytes> {
    let end = range.end.min(data.len() as u64);
    if range.start >= end {
        return Err(invalid_range());
    }
    Ok(data.slice(range.start as usize..end as usize))
}

/// The bytes of an `UploadPartCopy` range, which must lie in the source.
fn copy_range(data: &Bytes, range: &Range<u64>) -> Result<Bytes> {
    if range.end > data.len() as u64 {
        return Err(invalid_range());
    }
    read_range(data, range)
}

fn once(data: Bytes) -> ByteStream {
    Box::pin(futures_util::stream::iter([Ok(data)]))
}

#[async_trait]
impl S3Client for MemoryS3 {
    async fn head_bucket(&self) -> Result<()> {
        Ok(())
    }

    async fn put_object(&self, key: &str, body: Bytes, if_none_match: bool) -> Result<()> {
        self.store(key, body, if_none_match)
    }

    async fn get_object(&self, key: &str, range: Option<Range<u64>>) -> Result<GetObject> {
        let object = self.get(key)?;
        let data = match &range {
            Some(range) => read_range(&object.data, range)?,
            None => object.data.clone(),
        };
        Ok(GetObject {
            size: object.data.len() as u64,
            last_modified: object.modified,
            body: once(data),
        })
    }

    async fn head_object(&self, key: &str) -> Result<ObjectMeta> {
        let object = self.get(key)?;
        Ok(ObjectMeta {
            key: key.to_string(),
            size: object.data.len() as u64,
            last_modified: object.modified,
        })
    }

    async fn delete_object(&self, key: &str) -> Result<()> {
        self.state().objects.remove(key);
        Ok(())
    }

    async fn delete_objects(&self, keys: &[String]) -> Result<()> {
        let mut state = self.state();
        for key in keys {
            state.objects.remove(key);
        }
        Ok(())
    }

    async fn copy_object(&self, from: &str, to: &str, _size: u64) -> Result<()> {
        let object = self.get(from)?;
        self.store(to, object.data, false)
    }

    async fn create_multipart(&self, key: &str) -> Result<String> {
        let mut state = self.state();
        state.next_id += 1;
        let id = format!("upload-{}", state.next_id);
        let upload = Upload {
            key: key.to_string(),
            parts: BTreeMap::new(),
        };
        state.uploads.insert(id.clone(), upload);
        Ok(id)
    }

    async fn upload_part(
        &self,
        key: &str,
        upload_id: &str,
        number: u32,
        body: Bytes,
    ) -> Result<String> {
        if !(1..=MAX_PART_NUMBER).contains(&number) {
            return Err(Error::service(
                400,
                "InvalidArgument",
                "Part number must be an integer between 1 and 10000, inclusive.",
            ));
        }
        let mut state = self.state();
        let upload = state
            .uploads
            .get_mut(upload_id)
            .filter(|u| u.key == key)
            .ok_or_else(no_such_upload)?;
        let etag = format!("\"{}\"", crate::sigv4::hex_sha256(&body));
        upload.parts.insert(number, (etag.clone(), body));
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
        let data = copy_range(&self.get(from)?.data, &range)?;
        self.upload_part(key, upload_id, number, data).await
    }

    async fn complete_multipart(
        &self,
        key: &str,
        upload_id: &str,
        parts: &[CompletedPart],
        if_none_match: bool,
    ) -> Result<()> {
        let mut state = self.state();
        let upload = state
            .uploads
            .get(upload_id)
            .filter(|u| u.key == key)
            .ok_or_else(no_such_upload)?;
        if parts.is_empty() {
            return Err(Error::service(
                400,
                "MalformedXML",
                "At least one part must be listed.",
            ));
        }
        if parts.windows(2).any(|w| w[0].number >= w[1].number) {
            return Err(Error::service(
                400,
                "InvalidPartOrder",
                "The parts must be listed in ascending order.",
            ));
        }
        let mut data = BytesMut::new();
        for (i, part) in parts.iter().enumerate() {
            let bytes = match upload.parts.get(&part.number) {
                Some((etag, bytes)) if *etag == part.etag => bytes,
                _ => {
                    return Err(Error::service(
                        400,
                        "InvalidPart",
                        "A part was not uploaded.",
                    ));
                }
            };
            if i + 1 < parts.len() && (bytes.len() as u64) < MIN_PART {
                return Err(Error::service(
                    400,
                    "EntityTooSmall",
                    "A part but the last is smaller than 5 MiB.",
                ));
            }
            data.extend_from_slice(bytes);
        }
        if if_none_match && state.objects.contains_key(key) {
            return Err(precondition_failed());
        }
        state.uploads.remove(upload_id);
        let object = Object {
            data: data.freeze(),
            modified: SystemTime::now(),
        };
        state.objects.insert(key.to_string(), object);
        Ok(())
    }

    async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<()> {
        let mut state = self.state();
        if !state.uploads.get(upload_id).is_some_and(|u| u.key == key) {
            return Err(no_such_upload());
        }
        state.uploads.remove(upload_id);
        Ok(())
    }

    async fn list_objects_v2(&self, request: ListRequest<'_>) -> Result<ListPage> {
        let state = self.state();
        let after = request.continuation_token.unwrap_or("");
        let max = request.max_keys.unwrap_or(1000).max(1) as usize;
        // Keys and common prefixes in key order, each counted once.
        let mut entries: BTreeMap<String, Option<ObjectMeta>> = BTreeMap::new();
        for (key, object) in state.objects.range(request.prefix.to_string()..) {
            let Some(rest) = key.strip_prefix(request.prefix) else {
                break;
            };
            match request
                .delimiter
                .and_then(|d| rest.find(d).map(|i| i + d.len()))
            {
                Some(end) => {
                    entries.insert(format!("{}{}", request.prefix, &rest[..end]), None);
                }
                None => {
                    let meta = ObjectMeta {
                        key: key.clone(),
                        size: object.data.len() as u64,
                        last_modified: object.modified,
                    };
                    entries.insert(key.clone(), Some(meta));
                }
            }
        }
        let mut page = ListPage::default();
        let mut remaining = entries.into_iter().filter(|(k, _)| k.as_str() > after);
        for (key, meta) in remaining.by_ref().take(max) {
            page.next_token = Some(key.clone());
            match meta {
                Some(meta) => page.objects.push(meta),
                None => page.common_prefixes.push(key),
            }
        }
        if remaining.next().is_none() {
            page.next_token = None;
        }
        Ok(page)
    }
}
