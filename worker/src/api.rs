//! The worker contract (ADR 0010 amendment, #118): the messages on the
//! control WebSocket and the result bodies of the HTTP data requests. Core
//! and the worker both compile this module, so the two sides cannot drift.
//!
//! - Control: `GET /api/worker/ws` (WebSocket, `Authorization: Bearer
//!   <worker token>`). Every message is a JSON text frame `{"v": 2, "type":
//!   …, …}` ([`Envelope`]). The worker opens with [`WorkerMessage::Hello`];
//!   core answers [`CoreMessage::Welcome`] and then pushes
//!   [`CoreMessage::Assign`] — never more tasks than the declared capacity.
//! - Data: `GET /api/worker/tasks/{id}/content` (the file, `Range` honoured)
//!   and `POST /api/worker/tasks/{id}/result` ([`Envelope`]`<`[`TaskResult`]`>`),
//!   valid only for a task leased to the calling worker.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::exif::ExifMetadata;

mod analyze;
mod audio_meta;
mod faces;
pub use analyze::*;
pub use audio_meta::*;
pub use faces::*;

/// The protocol version every message carries in `v`.
pub const PROTOCOL_VERSION: u32 = 2;

/// Prefix of a worker token (`bbwrk_` + 32 random bytes, base64url).
pub const TOKEN_PREFIX: &str = "bbwrk_";

/// EXIF extraction (the first op).
pub const KIND_METADATA: &str = "metadata";

/// Downscaled WebP renditions of an image (#119): worker-only, core never
/// decodes or encodes images (ADR 0010 decisions 4, 8).
pub const KIND_THUMBNAILS: &str = "thumbnails";

/// The content types a `thumbnails` task is queued for — the formats the
/// worker decodes (GIF: its first frame). HEIC, RAW, video and PDF get a
/// type icon only.
pub const THUMBNAIL_TYPES: [&str; 6] = [
    "image/jpeg",
    "image/png",
    "image/webp",
    "image/gif",
    "image/tiff",
    "image/bmp",
];

/// Whether content of `content_type` gets a `thumbnails` task.
pub fn is_thumbnailable(content_type: &str) -> bool {
    THUMBNAIL_TYPES.contains(&content_type)
}

/// The thumbnail sizes: name (the multipart part name and the file suffix)
/// and the long edge in pixels. A smaller image keeps its own size (never
/// upscaled), so every size is always produced.
pub const THUMBNAIL_SIZES: [(&str, u32); 3] = [("mini", 128), ("small", 384), ("large", 1280)];

/// Largest single thumbnail part core accepts.
pub const MAX_THUMBNAIL_BYTES: usize = 2 * 1024 * 1024;

/// The content type of every thumbnail part (and of the public route).
pub const THUMBNAIL_CONTENT_TYPE: &str = "image/webp";

/// Whether `data` starts like a WebP file (`RIFF` <size> `WEBP`).
pub fn is_webp(data: &[u8]) -> bool {
    data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP"
}

/// A `thumbnails` result body: one `multipart/form-data` part per size,
/// named by the size, `image/webp`. `boundary` must not occur in any part
/// (pass the [`multipart_content_type`] made from the same boundary).
pub fn thumbnail_multipart(boundary: &str, parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, data) in parts {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; \
                 filename=\"{name}.webp\"\r\nContent-Type: {THUMBNAIL_CONTENT_TYPE}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

/// The `Content-Type` of a [`thumbnail_multipart`] body.
pub fn multipart_content_type(boundary: &str) -> String {
    format!("multipart/form-data; boundary={boundary}")
}

/// The control channel's path on core.
pub const WS_PATH: &str = "/api/worker/ws";

/// Path of a leased task's content.
pub fn content_path(task_id: Uuid) -> String {
    format!("/api/worker/tasks/{task_id}/content")
}

/// Path a leased task's result is posted to.
pub fn result_path(task_id: Uuid) -> String {
    format!("/api/worker/tasks/{task_id}/result")
}

/// A versioned message: `{"v": 2, <the message's own fields>}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub v: u32,
    #[serde(flatten)]
    pub msg: T,
}

impl<T> Envelope<T> {
    /// `msg` at [`PROTOCOL_VERSION`].
    pub fn new(msg: T) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            msg,
        }
    }
}

/// Worker → core over the WebSocket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerMessage {
    /// First message: the task kinds the worker runs and how many it takes
    /// at once.
    Hello {
        ops: Vec<String>,
        capacity: u32,
        worker_version: String,
        /// Model identities: `{"faces": ["sface/2021dec", …]}`
        /// ([`announce_face_models`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        models: Option<serde_json::Value>,
        /// How many of its tasks may wait on another service (the LLM) at
        /// once outside `capacity` (#121); 0 — the default — when no op
        /// waits. Core then gives it at most this many `analyze` tasks at a
        /// time.
        #[serde(default, skip_serializing_if = "is_zero")]
        waits: u32,
    },
    /// The task's CPU work is done and it now waits on another service
    /// (the `analyze` op's LLM call): up to the hello's `waits`, it no
    /// longer counts against `capacity`. Heartbeats continue until its
    /// result lands.
    Waiting { task_id: Uuid },
    /// The task is still running: extend its lease.
    Heartbeat { task_id: Uuid },
    /// The task failed; `retryable` schedules a retry with backoff.
    Fail {
        task_id: Uuid,
        error: String,
        retryable: bool,
    },
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Core → worker over the WebSocket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CoreMessage {
    /// The hello was accepted; send a heartbeat for every running task at
    /// least every `heartbeat_secs`.
    Welcome { heartbeat_secs: u64 },
    /// Run this task.
    Assign(Assignment),
    /// Stop working on this task (its lease is gone); its result would be
    /// refused.
    Cancel { task_id: Uuid },
}

/// One leased task with only the inputs its op needs (ADR 0010 decision 9):
/// never a path, a storage or the content hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    pub task_id: Uuid,
    pub kind: String,
    #[serde(default)]
    pub params: serde_json::Value,
    pub content_type: String,
    pub size: u64,
    /// The file's base name, for ops that parse it (title/year).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A task's result, posted as JSON to [`result_path`]. A `thumbnails`
/// result is binary instead: one `multipart/form-data` POST to the same
/// path, one `image/webp` part per [`THUMBNAIL_SIZES`] name — unless the
/// content does not decode (an image signature over corrupt or truncated
/// data): then [`TaskResult::Thumbnails`] with `none: true` completes the
/// task with no thumbnails. Core keeps any renditions stored earlier for
/// the hash (same bytes, so only a decoder change could get there).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskResult {
    Metadata(ExifMetadata),
    /// `{"kind": "thumbnails", "none": true}`: done, no renditions. Core
    /// refuses `none: false` (renditions travel as multipart).
    Thumbnails {
        none: bool,
    },
    /// Every face of the image with its embedding (#120).
    Faces(FacesResult),
    /// The image's dominant colours and keywords (#121).
    Analyze(AnalyzeResult),
    /// An audio file's tags or a video file's probe (#99); boxed, it would
    /// dwarf the other results.
    AudioMeta(Box<AudioMetaResult>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn messages_carry_the_version_and_a_type_tag() {
        let hello = Envelope::new(WorkerMessage::Hello {
            ops: vec![KIND_METADATA.into()],
            capacity: 2,
            worker_version: "0.1.0".into(),
            models: None,
            waits: 0,
        });
        let wire = serde_json::to_value(&hello).unwrap();
        assert_eq!(
            wire,
            json!({"v": 2, "type": "hello", "ops": ["metadata"], "capacity": 2,
                   "worker_version": "0.1.0"})
        );
        assert_eq!(
            serde_json::from_value::<Envelope<WorkerMessage>>(wire).unwrap(),
            hello
        );
    }

    #[test]
    fn assignment_round_trips_without_path_or_hash() {
        let task_id = Uuid::from_u128(7);
        let msg = Envelope::new(CoreMessage::Assign(Assignment {
            task_id,
            kind: KIND_METADATA.into(),
            params: json!({}),
            content_type: "image/jpeg".into(),
            size: 10,
            name: Some("a.jpg".into()),
        }));
        let wire = serde_json::to_string(&msg).unwrap();
        assert!(wire.contains(r#""type":"assign""#), "{wire}");
        assert!(!wire.contains("path") && !wire.contains("hash"), "{wire}");
        assert_eq!(
            serde_json::from_str::<Envelope<CoreMessage>>(&wire).unwrap(),
            msg
        );
    }

    #[test]
    fn results_are_tagged_by_kind() {
        let result = Envelope::new(TaskResult::Metadata(ExifMetadata {
            latitude: Some(1.5),
            ..Default::default()
        }));
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["kind"], "metadata");
        assert_eq!(wire["v"], PROTOCOL_VERSION);
        assert_eq!(
            serde_json::from_value::<Envelope<TaskResult>>(wire).unwrap(),
            result
        );
    }

    #[test]
    fn no_thumbnails_is_a_json_result() {
        let wire =
            serde_json::to_value(Envelope::new(TaskResult::Thumbnails { none: true })).unwrap();
        assert_eq!(wire, json!({"v": 2, "kind": "thumbnails", "none": true}));
    }

    #[test]
    fn unknown_types_are_rejected() {
        let bad = json!({"v": 2, "type": "launch_missiles"});
        assert!(serde_json::from_value::<Envelope<WorkerMessage>>(bad).is_err());
    }

    #[test]
    fn thumbnail_contract() {
        assert!(is_thumbnailable("image/jpeg") && is_thumbnailable("image/gif"));
        assert!(!is_thumbnailable("image/heic") && !is_thumbnailable("video/mp4"));
        assert!(is_webp(b"RIFF\x10\0\0\0WEBPVP8 "));
        assert!(!is_webp(b"RIFF\x10\0\0\0WAVE") && !is_webp(b"RIFF"));
        let edges: Vec<u32> = THUMBNAIL_SIZES.iter().map(|(_, px)| *px).collect();
        assert!(edges.is_sorted(), "sizes ascend: {edges:?}");
    }

    #[test]
    fn thumbnail_multipart_frames_every_part() {
        let body = thumbnail_multipart("XyZ", &[("mini", b"ab"), ("large", b"cd")]);
        let text = String::from_utf8(body).unwrap();
        assert!(text.starts_with("--XyZ\r\nContent-Disposition: form-data; name=\"mini\""));
        assert!(text.contains("Content-Type: image/webp\r\n\r\nab\r\n--XyZ\r\n"));
        assert!(text.ends_with("cd\r\n--XyZ--\r\n"), "{text}");
        assert_eq!(
            multipart_content_type("XyZ"),
            "multipart/form-data; boundary=XyZ"
        );
    }

    #[test]
    fn data_paths() {
        let id = Uuid::from_u128(1);
        assert_eq!(content_path(id), format!("/api/worker/tasks/{id}/content"));
        assert_eq!(result_path(id), format!("/api/worker/tasks/{id}/result"));
    }
}
