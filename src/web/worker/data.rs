//! The worker's data requests (ADR 0010 decision 3): plain HTTP beside the
//! control WebSocket, so a large original never blocks it. Both answer 404
//! for any task this worker does not hold an unexpired lease on — another
//! worker's, a finished one, an unknown id alike — and the worker drops such
//! a task without reporting a failure (its lease is gone). A file that
//! vanishes between locating and reading it is a 409, which the worker
//! reports as a retryable failure, so 404 keeps meaning "not yours".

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
    ApiError, AppState, MessageResponse, bad_request, conflict, content, internal, message,
    not_found, not_found_msg,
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
            content::file_response(&storage, &path, &method, &headers, false)
                .await
                .map_err(vanished_is_conflict)
        }
        // Like core's own run: content garbage-collected meanwhile leaves
        // nothing to do — the task is done, and the 404 tells the worker to
        // drop it.
        Source::Gone => {
            queue::complete_for_worker(&state.db, id, worker.id).await?;
            state.workers.task_done(worker.id);
            Err(not_found_msg("Task content no longer exists"))
        }
        // Changed outside ByteBurrow, re-hash pending: transient, the worker
        // reports a retryable failure.
        Source::Stale => Err(conflict("Task content is being re-hashed")),
    }
}

/// `POST /api/worker/tasks/{id}/result`: a JSON [`TaskResult`] (binary
/// results — thumbnails, #119 — will arrive as `multipart/form-data` here).
/// Validated, stored in the typed tables and the task completed in one
/// transaction, fenced on this worker holding the task.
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
            metadata::store(&state.db, &task.hash, &exif, Some((id, worker.id)))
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

/// The file vanished or was replaced after `locate` (a 404 from the read
/// API): transient, like `Source::Stale` — the retry locates it anew.
fn vanished_is_conflict(e: ApiError) -> ApiError {
    match e {
        ApiError::NotFound { .. } | ApiError::NotFoundMsg { .. } => {
            conflict("Task content changed while being read")
        }
        other => other,
    }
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

    #[test]
    fn a_vanished_file_is_a_conflict_not_a_lost_lease() {
        let status = |e: ApiError| axum::response::IntoResponse::into_response(e).status();
        assert_eq!(
            status(vanished_is_conflict(not_found_msg("File not found"))),
            axum::http::StatusCode::CONFLICT
        );
        assert_eq!(
            status(vanished_is_conflict(bad_request("x"))),
            axum::http::StatusCode::BAD_REQUEST
        );
    }
}
