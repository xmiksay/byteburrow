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
use axum::extract::{FromRequest, Multipart, Path, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use byteburrow_worker::api::{Envelope, PROTOCOL_VERSION, TaskResult};
use uuid::Uuid;

use super::WorkerAuth;
use crate::face::{self, store::Stored};
use crate::job::metadata::{self, Source};
use crate::job::queue;
use crate::storage::thumbnail;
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
    // Every entry of the hash holds the same bytes: any readable one.
    match metadata::locate(&state.db, &task.hash, &|_| true)
        .await
        .map_err(|e| internal(format!("locating task content: {e:#}")))?
    {
        Source::File { storage, path, .. } => {
            // Data access on behalf of the storage owner (ADR 0010
            // decision 7): logged with the worker, never the path.
            tracing::debug!(worker = %worker.name, task_id = %id, "Worker reads task content");
            content::file_response(&state.db, &storage, &path, &method, &headers, false)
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

/// `POST /api/worker/tasks/{id}/result`: a JSON [`TaskResult`], or for a
/// `thumbnails` task a `multipart/form-data` body of WebP renditions
/// ([`super::thumbnails`]) — or the JSON "no thumbnails" of content that
/// does not decode as an image, which completes the task with no
/// `thumbnail` row. Validated, stored and the task completed in one
/// transaction, fenced on this worker holding the task — a result for a
/// task it no longer holds stores nothing (404).
pub(super) async fn result_handler(
    WorkerAuth(worker): WorkerAuth,
    Path(id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Result<Json<MessageResponse>, ApiError> {
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let multipart = content_type.starts_with("multipart/form-data");
    if !multipart && !content_type.starts_with("application/json") {
        return Err(bad_request(
            "Expected an application/json or multipart/form-data result",
        ));
    }
    let task = queue::leased_to(&state.db, id, worker.id)
        .await?
        .ok_or_else(|| not_found("Task", id))?;
    let stored = if multipart {
        expect_kind(&task, queue::KIND_THUMBNAILS)?;
        let body = Multipart::from_request(request, &state)
            .await
            .map_err(|e| bad_request(e.body_text()))?;
        let parts = super::thumbnails::read_parts(body).await?;
        let dir = std::path::Path::new(&state.config.thumbnail_storage);
        thumbnail::store(&state.db, dir, &task.hash, &parts, (id, worker.id))
            .await
            .map_err(|e| internal(format!("storing worker thumbnails: {e:#}")))?
    } else {
        let body = Bytes::from_request(request, &state)
            .await
            .map_err(IntoResponse::into_response)
            .map_err(|r| {
                if r.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    ApiError::TooLarge {
                        msg: "Result body too large".into(),
                    }
                } else {
                    bad_request("Unreadable result body")
                }
            })?;
        match parse_result(&body)? {
            TaskResult::Metadata(exif) => {
                expect_kind(&task, queue::KIND_METADATA)?;
                exif.validate().map_err(bad_request)?;
                metadata::store(&state.db, &task.hash, &exif, Some((id, worker.id)))
                    .await
                    .map_err(|e| internal(format!("storing a worker result: {e:#}")))?
            }
            TaskResult::Faces(faces) => {
                expect_kind(&task, queue::KIND_FACES)?;
                let model = queue::faces_model(&task.params_key)
                    .ok_or_else(|| internal("faces task of an unknown model"))?;
                faces.validate(&model).map_err(bad_request)?;
                match face::store::store(
                    &state.db,
                    &task.hash,
                    &model,
                    &faces,
                    &state.config.face,
                    (id, worker.id),
                )
                .await
                .map_err(|e| internal(format!("storing worker faces: {e:#}")))?
                {
                    Stored::Done => true,
                    Stored::LeaseLost => false,
                    // Another model's detection landed first: the retry is
                    // assigned those faces (409 = retryable).
                    Stored::Mismatch => {
                        return Err(conflict("The image's faces changed; retry"));
                    }
                }
            }
            TaskResult::Analyze(analysis) => {
                expect_kind(&task, queue::KIND_ANALYZE)?;
                analysis.validate().map_err(bad_request)?;
                crate::job::analyze::store(&state.db, &task.hash, &analysis, (id, worker.id))
                    .await
                    .map_err(|e| internal(format!("storing a worker analysis: {e:#}")))?
            }
            TaskResult::AudioMeta(found) => {
                expect_kind(&task, queue::KIND_AUDIO_META)?;
                found.validate().map_err(bad_request)?;
                crate::job::audio_meta::store(&state.db, &task.hash, &found, Some((id, worker.id)))
                    .await
                    .map_err(|e| internal(format!("storing a worker audio_meta result: {e:#}")))?
            }
            TaskResult::Thumbnails { none } => {
                expect_kind(&task, queue::KIND_THUMBNAILS)?;
                if !none {
                    return Err(bad_request("Thumbnails are sent as multipart/form-data"));
                }
                // Renditions stored earlier for this hash stay: the bytes
                // are the same, only a forced re-run on another decoder
                // could fail where an earlier run succeeded.
                queue::complete_for_worker(&state.db, id, worker.id).await?
            }
        }
    };
    if !stored {
        return Err(not_found("Task", id));
    }
    state.workers.task_done(worker.id);
    Ok(message("Result stored"))
}

/// A result of the `kind` op for `task`, or 400.
fn expect_kind(task: &crate::entity::task::Model, kind: &str) -> Result<(), ApiError> {
    if task.kind == kind {
        return Ok(());
    }
    Err(bad_request(format!(
        "A {kind} result for a {} task",
        task.kind
    )))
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
        assert!(parse_result(br#"{"v":3,"kind":"metadata","latitude":1.0}"#).is_ok());
        assert!(parse_result(br#"{"v":2,"kind":"metadata"}"#).is_err());
        assert!(parse_result(br#"{"v":3,"kind":"thumbnails"}"#).is_err());
        assert_eq!(
            parse_result(br#"{"v":3,"kind":"thumbnails","none":true}"#).ok(),
            Some(TaskResult::Thumbnails { none: true })
        );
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
