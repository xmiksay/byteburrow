//! The worker's ops: one per task kind it runs. An op is a type
//! implementing [`Op`], listed in [`all`] — metadata, thumbnails (#119),
//! faces (#120), analyze (#121: colours + keywords), audio_meta (#99:
//! audio tags, video probe). Ops run on a blocking
//! thread and reach core's data only through [`CoreData`]; an op that then
//! waits on another service (the LLM) returns that wait as [`Staged::Wait`].

use std::io::Cursor;
use std::ops::Range;
use std::sync::Arc;

use uuid::Uuid;

use crate::api::{Assignment, FaceModel, KIND_METADATA, TaskResult};
use crate::exif;
use crate::llm::Llm;

mod analyze;
mod audio_meta;
pub mod faces;
mod thumbnails;
pub use analyze::Analyze;
pub use audio_meta::AudioMeta;
pub use faces::{FaceSettings, Faces};
pub use thumbnails::{ThumbnailSettings, Thumbnails};

/// Why an op failed; `retryable` is forwarded to core's backoff. With
/// `lease_lost` core no longer holds the task for this worker (it answered
/// 404): there is nobody to report to, the task is dropped silently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpError {
    pub message: String,
    pub retryable: bool,
    pub lease_lost: bool,
}

impl OpError {
    pub fn retryable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
            lease_lost: false,
        }
    }

    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            lease_lost: false,
        }
    }

    pub fn lease_lost(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            lease_lost: true,
        }
    }
}

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Core's data endpoint as an op sees it (a fake in tests).
pub trait CoreData: Send + Sync {
    /// The task's content — `range` only, when given — refused beyond
    /// `limit` bytes.
    fn content(
        &self,
        task_id: Uuid,
        range: Option<Range<u64>>,
        limit: u64,
    ) -> Result<Vec<u8>, OpError>;
}

/// What an op produces, posted to the task's result path.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// A JSON result.
    Json(TaskResult),
    /// WebP renditions, one per size name (a multipart body).
    Thumbnails(Vec<(&'static str, Vec<u8>)>),
}

/// The rest of a task once its CPU work is done: a wait on another service
/// (the `analyze` op's LLM call) that yields the output. Infallible — a
/// failing service only makes the output smaller.
pub type Wait = Box<dyn FnOnce() -> Output + Send>;

/// What [`Op::run_staged`] returns.
pub enum Staged {
    /// The output.
    Done(Output),
    /// The output after a wait, which the client runs without the task's
    /// CPU permit, under its own bound.
    Wait(Wait),
}

/// One task kind the worker runs.
pub trait Op: Send + Sync {
    /// The task kind (`task.kind` in core).
    fn kind(&self) -> &'static str;
    /// Run `task` (on a blocking thread) and return its result.
    fn run(&self, task: &Assignment, core: &dyn CoreData) -> Result<Output, OpError>;
    /// [`Op::run`] split at a wait on another service; the client calls
    /// this one.
    fn run_staged(&self, task: &Assignment, core: &dyn CoreData) -> Result<Staged, OpError> {
        self.run(task, core).map(Staged::Done)
    }
    /// Whether [`Op::run_staged`] may return [`Staged::Wait`] (the hello
    /// then declares `waits`).
    fn waits(&self) -> bool {
        false
    }
    /// The face embedding models it serves (announced in the hello).
    fn models(&self) -> Vec<FaceModel> {
        Vec::new()
    }
    /// The content types it renders, announced in the hello
    /// (`content_types`; patterns per `api::is_type_pattern`) — core
    /// queues and assigns the kind only for those. Empty: the op announces
    /// no types; core then takes no task of a kind that needs them
    /// (`thumbnails`) from this worker.
    fn content_types(&self) -> &'static [&'static str] {
        &[]
    }
}

/// Every op this build runs; `faces` only when its models loaded.
/// `analyze` always — with keywords only when `llm` is given.
pub fn all(
    thumbnails: ThumbnailSettings,
    llm: Option<Arc<Llm>>,
    faces: Option<Faces>,
) -> Vec<Arc<dyn Op>> {
    let mut ops: Vec<Arc<dyn Op>> = vec![
        Arc::new(Metadata),
        Arc::new(Thumbnails(thumbnails)),
        Arc::new(Analyze {
            max_pixels: thumbnails.max_pixels,
            llm,
        }),
        Arc::new(AudioMeta),
    ];
    if let Some(faces) = faces {
        ops.push(Arc::new(faces));
    }
    ops
}

/// EXIF extraction (`metadata`): core sends only images.
pub struct Metadata;

/// A JPEG's EXIF sits in its first segments; one ranged request for the head
/// usually suffices.
const HEAD_BYTES: u64 = 256 * 1024;
/// Largest image read whole when the head is not enough (other containers
/// may keep EXIF anywhere). A larger one fails permanently — visible in
/// `task.last_error` — rather than storing an empty result core's own
/// fallback (which reads any size) would not have.
pub(crate) const MAX_FULL_BYTES: u64 = 256 * 1024 * 1024;

impl Op for Metadata {
    fn kind(&self) -> &'static str {
        KIND_METADATA
    }

    fn run(&self, task: &Assignment, core: &dyn CoreData) -> Result<Output, OpError> {
        self.extract(task, core).map(Output::Json)
    }
}

impl Metadata {
    fn extract(&self, task: &Assignment, core: &dyn CoreData) -> Result<TaskResult, OpError> {
        let empty = || Ok(TaskResult::Metadata(exif::ExifMetadata::default()));
        if !task.content_type.starts_with("image/") {
            return empty();
        }
        if task.size > HEAD_BYTES {
            let head = core.content(task.task_id, Some(0..HEAD_BYTES), HEAD_BYTES)?;
            if let Ok(found) = exif::try_extract(&mut Cursor::new(head)) {
                return Ok(TaskResult::Metadata(found));
            }
            if task.size > MAX_FULL_BYTES {
                return Err(OpError::permanent(format!(
                    "no EXIF in the first {} KiB and the image ({} bytes) is over the \
                     worker's {} MiB full-read limit",
                    HEAD_BYTES / 1024,
                    task.size,
                    MAX_FULL_BYTES / (1024 * 1024)
                )));
            }
        }
        let full = core.content(task.task_id, None, MAX_FULL_BYTES)?;
        Ok(TaskResult::Metadata(
            exif::try_extract(&mut Cursor::new(full)).unwrap_or_default(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serves `data`, recording each requested range.
    struct Fake {
        data: Vec<u8>,
        requests: Mutex<Vec<Option<Range<u64>>>>,
    }

    impl CoreData for Fake {
        fn content(
            &self,
            _task_id: Uuid,
            range: Option<Range<u64>>,
            _limit: u64,
        ) -> Result<Vec<u8>, OpError> {
            self.requests.lock().unwrap().push(range.clone());
            let r = range.unwrap_or(0..self.data.len() as u64);
            let end = (r.end as usize).min(self.data.len());
            Ok(self.data[r.start as usize..end].to_vec())
        }
    }

    fn jpeg_with_make(padding: usize) -> Vec<u8> {
        let mut writer = ::exif::experimental::Writer::new();
        let make = ::exif::Field {
            tag: ::exif::Tag::Make,
            ifd_num: ::exif::In::PRIMARY,
            value: ::exif::Value::Ascii(vec![b"Nikon".to_vec()]),
        };
        writer.push_field(&make);
        let mut tiff = Cursor::new(Vec::new());
        writer.write(&mut tiff, false).unwrap();
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(&tiff.into_inner());
        let len = u16::try_from(payload.len() + 2).unwrap();
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&len.to_be_bytes());
        jpeg.extend_from_slice(&payload);
        jpeg.extend(std::iter::repeat_n(0u8, padding));
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    fn assignment(content_type: &str, size: usize) -> Assignment {
        Assignment {
            task_id: Uuid::from_u128(1),
            kind: KIND_METADATA.into(),
            params: serde_json::json!({}),
            content_type: content_type.into(),
            size: size as u64,
            name: None,
        }
    }

    fn make(result: Output) -> serde_json::Value {
        let Output::Json(TaskResult::Metadata(m)) = result else {
            panic!("not a metadata result: {result:?}");
        };
        m.custom
            .get(exif::EXIF_CUSTOM_KEY)
            .map_or(serde_json::Value::Null, |v| v["make"].clone())
    }

    #[test]
    fn a_large_jpeg_is_read_by_its_head_only() {
        let data = jpeg_with_make(2 * HEAD_BYTES as usize);
        let fake = Fake {
            data: data.clone(),
            requests: Mutex::default(),
        };
        let out = Metadata
            .run(&assignment("image/jpeg", data.len()), &fake)
            .unwrap();
        assert_eq!(make(out), "Nikon");
        assert_eq!(*fake.requests.lock().unwrap(), vec![Some(0..HEAD_BYTES)]);
    }

    #[test]
    fn a_small_image_is_read_whole_and_no_exif_is_an_empty_result() {
        let fake = Fake {
            data: b"\x89PNG\r\n\x1a\nnot really".to_vec(),
            requests: Mutex::default(),
        };
        let out = Metadata.run(&assignment("image/png", 18), &fake).unwrap();
        assert_eq!(out, Output::Json(TaskResult::Metadata(Default::default())));
        assert_eq!(*fake.requests.lock().unwrap(), vec![None]);
    }

    #[test]
    fn a_huge_image_without_exif_in_its_head_fails_permanently() {
        let fake = Fake {
            data: vec![0u8; 1024],
            requests: Mutex::default(),
        };
        let err = Metadata
            .run(
                &assignment("image/tiff", MAX_FULL_BYTES as usize + 1),
                &fake,
            )
            .unwrap_err();
        assert!(!err.retryable && !err.lease_lost, "{err:?}");
        assert_eq!(*fake.requests.lock().unwrap(), vec![Some(0..HEAD_BYTES)]);
    }

    #[test]
    fn non_images_are_not_fetched() {
        let fake = Fake {
            data: vec![],
            requests: Mutex::default(),
        };
        Metadata.run(&assignment("text/plain", 5), &fake).unwrap();
        assert!(fake.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn every_op_has_a_distinct_kind() {
        let kinds: Vec<_> = all(ThumbnailSettings::default(), None, None)
            .iter()
            .map(|op| op.kind())
            .collect();
        assert_eq!(
            kinds,
            [
                KIND_METADATA,
                crate::api::KIND_THUMBNAILS,
                crate::api::KIND_ANALYZE,
                crate::api::KIND_AUDIO_META
            ]
        );
    }
}
