//! The worker's data requests (ADR 0010 decision 3): plain HTTP beside the
//! control WebSocket, so a large original never blocks it. Both answer 404
//! for any task this worker does not hold an unexpired lease on — another
//! worker's, a finished one, an unknown id alike.

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, header};
use axum::response::Response;
use byteburrow_worker::api::{Envelope, PROTOCOL_VERSION, TaskResult};
use uuid::Uuid;

use super::WorkerAuth;
use crate::job::metadata::{self, Source};
use crate::job::queue;
use crate::web::{
    ApiError, AppState, MessageResponse, bad_request, content, internal, message, not_found,
    not_found_msg,
};

/// `GET /api/worker/tasks/{id}/content`: the task's file, streamed through
/// the shared read API and response builder (Range, ETag).
pub(super) async fn content_handler(
    WorkerAuth(worker): WorkerAuth,
    Path(id): Path<Uuid>,
    method: Method,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Result<Response, ApiError> {
    let task = queue::leased_to(&state.db, id, worker.id)
        .await?
        .ok_or_else(|| not_found("Task", id))?;
    match metadata::locate(&state.db, &task.hash)
        .await
        .map_err(|e| internal(format!("locating task content: {e:#}")))?
    {
        Source::File { storage, path, .. } => {
            // Data access on behalf of the storage owner (ADR 0010
            // decision 7): logged with the worker, never the path.
            tracing::debug!(worker = %worker.name, task_id = %id, "Worker reads task content");
            content::file_response(&storage, &path, &method, &headers, false).await
        }
        Source::Gone | Source::Stale => Err(not_found_msg("Task content not available")),
    }
}

/// `POST /api/worker/tasks/{id}/result`: a JSON [`TaskResult`] (binary
/// results — thumbnails, #119 — will arrive as `multipart/form-data` here).
/// Validated, stored in the typed tables and the task completed in one
/// transaction, fenced on the lease.
pub(super) async fn result_handler(
    WorkerAuth(worker): WorkerAuth,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Result<Json<MessageResponse>, ApiError> {
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if !is_json {
        return Err(bad_request("Expected an application/json result"));
    }
    let task = queue::leased_to(&state.db, id, worker.id)
        .await?
        .ok_or_else(|| not_found("Task", id))?;
    let result = parse_result(&body)?;
    let stored = match result {
        TaskResult::Metadata(exif) => {
            if task.kind != queue::KIND_METADATA {
                return Err(bad_request(format!(
                    "A metadata result for a {} task",
                    task.kind
                )));
            }
            exif.validate().map_err(bad_request)?;
            metadata::store(&state.db, &task.hash, &exif, Some(&task))
                .await
                .map_err(|e| internal(format!("storing a worker result: {e:#}")))?
        }
    };
    if !stored {
        return Err(not_found("Task", id));
    }
    state.workers.task_done(worker.id);
    Ok(message("Result stored"))
}

fn parse_result(body: &[u8]) -> Result<TaskResult, ApiError> {
    let envelope: Envelope<TaskResult> =
        serde_json::from_slice(body).map_err(|e| bad_request(format!("Invalid result: {e}")))?;
    if envelope.v != PROTOCOL_VERSION {
        return Err(bad_request(format!(
            "Protocol v{} is not supported (v{PROTOCOL_VERSION})",
            envelope.v
        )));
    }
    Ok(envelope.msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_need_the_current_version_and_a_known_kind() {
        assert!(parse_result(br#"{"v":1,"kind":"metadata","latitude":1.0}"#).is_ok());
        assert!(parse_result(br#"{"v":2,"kind":"metadata"}"#).is_err());
        assert!(parse_result(br#"{"v":1,"kind":"thumbnails"}"#).is_err());
        assert!(parse_result(b"not json").is_err());
    }
}
