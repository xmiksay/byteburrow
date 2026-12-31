//! The worker contract (ADR 0010, #118): the messages on the
//! control WebSocket and the result bodies of the HTTP data requests. Core
//! and the worker both compile this module, so the two sides cannot drift.
//!
//! - Control: `GET /api/worker/ws` (WebSocket, `Authorization: Bearer
//!   <worker token>`). Every message is a JSON text frame `{"v": 3, "type":
//!   …, …}` ([`Envelope`]). The worker opens with [`WorkerMessage::Hello`];
//!   core answers [`CoreMessage::Welcome`] and then pushes
//!   [`CoreMessage::Assign`] — never more tasks than the declared capacity.
//! - Data: `GET /api/worker/tasks/{id}/content` (the file, `Range` honoured)
//!   and `POST /api/worker/tasks/{id}/result` ([`Envelope`]`<`[`TaskResult`]`>`),
//!   valid only for a task leased to the calling worker.

use std::collections::BTreeMap;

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
pub const PROTOCOL_VERSION: u32 = 3;

/// Prefix of a worker token (`bbwrk_` + 32 random bytes, base64url).
pub const TOKEN_PREFIX: &str = "bbwrk_";

/// EXIF extraction (the first op).
pub const KIND_METADATA: &str = "metadata";

/// Downscaled WebP renditions of an image (#119): worker-only, core never
/// decodes or encodes images (ADR 0010 decisions 4, 8).
pub const KIND_THUMBNAILS: &str = "thumbnails";

/// The raster formats the worker's image ops (`faces`, `analyze`) decode
/// (GIF: its first frame); core queues them for these. Not the `thumbnails`
/// types: those the worker announces in its hello (`content_types`, #124).
pub const RASTER_TYPES: [&str; 6] = [
    "image/jpeg",
    "image/png",
    "image/webp",
    "image/gif",
    "image/tiff",
    "image/bmp",
];

/// Whether content of `content_type` gets `faces` and `analyze` tasks.
pub fn is_raster_image(content_type: &str) -> bool {
    RASTER_TYPES.contains(&content_type)
}

/// Longest content-type pattern a hello may announce, in bytes.
pub const MAX_TYPE_PATTERN_LEN: usize = 127;

/// Most content-type patterns a hello may announce per op.
pub const MAX_TYPE_PATTERNS: usize = 64;

/// Whether `pattern` is a content-type pattern a hello may announce: a
/// lower-case `type/subtype`, or `type/*` for every subtype of a type —
/// never `*/*`. Letters, digits and `!#$&^_.+-` only (RFC 6838).
pub fn is_type_pattern(pattern: &str) -> bool {
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"!#$&^_.+-".contains(&b))
    };
    pattern.len() <= MAX_TYPE_PATTERN_LEN
        && pattern
            .split_once('/')
            .is_some_and(|(kind, sub)| token(kind) && (sub == "*" || token(sub)))
}

/// Whether the announced `pattern` ([`is_type_pattern`]) covers
/// `content_type`.
pub fn type_matches(pattern: &str, content_type: &str) -> bool {
    match pattern.strip_suffix("/*") {
        Some(kind) => content_type
            .strip_prefix(kind)
            .is_some_and(|rest| rest.starts_with('/')),
        None => pattern == content_type,
    }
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

/// A versioned message: `{"v": 3, <the message's own fields>}`.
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
        /// Per op, the content types it renders (#124):
        /// `{"thumbnails": ["image/jpeg", "image/svg+xml", "audio/*", …]}`
        /// ([`is_type_pattern`]). Core queues `thumbnails` only for the
        /// types its workers announced and assigns a task only to a worker
        /// announcing the content's type.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        content_types: BTreeMap<String, Vec<String>>,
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
mod tests;
