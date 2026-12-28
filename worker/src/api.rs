//! The worker contract (ADR 0010 amendment, #118): the messages on the
//! control WebSocket and the result bodies of the HTTP data requests. Core
//! and the worker both compile this module, so the two sides cannot drift.
//!
//! - Control: `GET /api/worker/ws` (WebSocket, `Authorization: Bearer
//!   <worker token>`). Every message is a JSON text frame `{"v": 1, "type":
//!   …, …}` ([`Envelope`]). The worker opens with [`WorkerMessage::Hello`];
//!   core answers [`CoreMessage::Welcome`] and then pushes
//!   [`CoreMessage::Assign`] — never more tasks than the declared capacity.
//! - Data: `GET /api/worker/tasks/{id}/content` (the file, `Range` honoured)
//!   and `POST /api/worker/tasks/{id}/result` ([`Envelope`]`<`[`TaskResult`]`>`),
//!   valid only for a task leased to the calling worker.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::exif::ExifMetadata;

/// The protocol version every message carries in `v`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Prefix of a worker token (`bbwrk_` + 32 random bytes, base64url).
pub const TOKEN_PREFIX: &str = "bbwrk_";

/// EXIF extraction (the first op).
pub const KIND_METADATA: &str = "metadata";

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

/// A versioned message: `{"v": 1, <the message's own fields>}`.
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
        /// Model identities (faces, keywords — #120, #121).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        models: Option<serde_json::Value>,
    },
    /// The task is still running: extend its lease.
    Heartbeat { task_id: Uuid },
    /// The task failed; `retryable` schedules a retry with backoff.
    Fail {
        task_id: Uuid,
        error: String,
        retryable: bool,
    },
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

/// A task's result, posted as JSON to [`result_path`]. Binary results
/// (thumbnails, #119) will come as `multipart/form-data` to the same path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskResult {
    Metadata(ExifMetadata),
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
        });
        let wire = serde_json::to_value(&hello).unwrap();
        assert_eq!(
            wire,
            json!({"v": 1, "type": "hello", "ops": ["metadata"], "capacity": 2,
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
        assert_eq!(wire["v"], 1);
        assert_eq!(
            serde_json::from_value::<Envelope<TaskResult>>(wire).unwrap(),
            result
        );
    }

    #[test]
    fn unknown_types_are_rejected() {
        let bad = json!({"v": 1, "type": "launch_missiles"});
        assert!(serde_json::from_value::<Envelope<WorkerMessage>>(bad).is_err());
    }

    #[test]
    fn data_paths() {
        let id = Uuid::from_u128(1);
        assert_eq!(content_path(id), format!("/api/worker/tasks/{id}/content"));
        assert_eq!(result_path(id), format!("/api/worker/tasks/{id}/result"));
    }
}
