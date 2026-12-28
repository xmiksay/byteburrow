//! Turning a task claimed for a worker into the `assign` message: only the
//! inputs the op needs (ADR 0010 decision 9) — content type, size, base
//! name, params — never the path, the storage or the hash. Tasks that need
//! no worker after all are settled by core right away.

use byteburrow_worker::api::{Assignment, KIND_METADATA, KIND_THUMBNAILS, is_thumbnailable};
use sea_orm::DatabaseConnection;

use crate::entity::task;
use crate::job::metadata::{Source, locate, stale};
use crate::job::queue::name_vetoes_thumbnails;

/// What to do with a claimed task.
pub(super) enum Prepared {
    /// Send it to the worker.
    Assign(Assignment),
    /// Nothing for a worker to do (content gone, not a type the op takes):
    /// complete it.
    Done,
    /// It cannot run now: record a failed attempt.
    Failed { error: String, retryable: bool },
}

pub(super) async fn prepare(db: &DatabaseConnection, task: &task::Model) -> Prepared {
    // Which content the kind's op takes (by the type it is given); anything
    // else needs no worker. Thumbnails go by the magic bytes: the entry
    // found need not be the one that queued the task, and its name may not
    // say image while the content is one (or the other way round) — unless
    // the name is an image type the worker does not render (a camera RAW
    // sniffs as TIFF), which settles it.
    let (wanted, by_content): (fn(&str) -> bool, bool) = match task.kind.as_str() {
        KIND_METADATA => (|content_type| content_type.starts_with("image/"), false),
        KIND_THUMBNAILS => (is_thumbnailable, true),
        _ => {
            return Prepared::Failed {
                error: format!("no worker preparation for kind {}", task.kind),
                retryable: false,
            };
        }
    };
    match locate(db, &task.hash).await {
        Ok(Source::Gone) => Prepared::Done,
        Ok(Source::Stale) => Prepared::Failed {
            error: format!("{:#}", stale(&task.hash)),
            retryable: true,
        },
        Ok(Source::File {
            path,
            size,
            content_type,
            sniffed,
            ..
        }) => {
            let content_type = if by_content { sniffed } else { content_type };
            if !wanted(content_type) || (by_content && name_vetoes_thumbnails(&path)) {
                return Prepared::Done;
            }
            Prepared::Assign(Assignment {
                task_id: task.id,
                kind: task.kind.clone(),
                params: task.params.clone(),
                content_type: content_type.to_string(),
                size,
                name: path.rsplit('/').next().map(str::to_string),
            })
        }
        Err(e) => Prepared::Failed {
            retryable: crate::job::is_transient(&e),
            error: format!("{e:#}"),
        },
    }
}
