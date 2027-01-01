//! Turning a task claimed for a worker into the `assign` message: only the
//! inputs the op needs (ADR 0010 decision 9) — content type, size, base
//! name, params — never the path, the storage or the hash. Tasks that need
//! no worker after all are settled by core right away.

use byteburrow_worker::api::{
    Assignment, BBox, FacesParams, KIND_ANALYZE, KIND_AUDIO_META, KIND_FACES, KIND_METADATA,
    KIND_THUMBNAILS, StoredFace, is_media, is_raster_image,
};
use sea_orm::{ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder};

use crate::entity::{face, task};
use crate::job::metadata::{Source, is_image, locate, stale};
use crate::job::thumbnail_types::{covers, stored_type_covered};

/// What to do with a claimed task.
pub(super) enum Prepared {
    /// Send it to the worker.
    Assign(Assignment),
    /// Nothing for a worker to do (content gone, not a type the op takes):
    /// complete it.
    Done,
    /// A `thumbnails` task of content no type the worker announced covers
    /// and whose stored types the effective set does not cover either
    /// (#124): drop it (`queue::discard`), so the thumbnail backfill queues
    /// it again once a worker renders the type.
    Unrendered,
    /// It cannot run now: record a failed attempt.
    Failed { error: String, retryable: bool },
}

/// `thumbnail_types` are the patterns the worker announced (#124): only
/// content they cover is assigned as `thumbnails`.
pub(super) async fn prepare(
    db: &DatabaseConnection,
    task: &task::Model,
    thumbnail_types: &[String],
) -> Prepared {
    // Which content the kind's op takes, by the type `locate` detects from
    // the current bytes and name of an entry holding the hash, preferring
    // one the op takes; anything else needs no worker.
    let renders = |t: &str| covers(thumbnail_types, t);
    let wanted: &(dyn Fn(&str) -> bool + Sync) = match task.kind.as_str() {
        KIND_METADATA => &is_image,
        KIND_THUMBNAILS => &renders,
        KIND_FACES | KIND_ANALYZE => &is_raster_image,
        KIND_AUDIO_META => &is_media,
        _ => {
            return Prepared::Failed {
                error: format!("no worker preparation for kind {}", task.kind),
                retryable: false,
            };
        }
    };
    // An unknown model never becomes known by retrying (a DB error may pass).
    let model = if task.kind == KIND_FACES {
        match crate::job::queue::faces_model(&task.params_key) {
            Some(model) => Some(model),
            None => {
                return Prepared::Failed {
                    error: format!("faces task of an unknown model {}", task.params_key),
                    retryable: false,
                };
            }
        }
    } else {
        None
    };
    match locate(db, &task.hash, wanted).await {
        Ok(Source::Gone) => Prepared::Done,
        Ok(Source::Stale) => Prepared::Failed {
            error: format!("{:#}", stale(&task.hash)),
            retryable: true,
        },
        Ok(Source::File {
            path,
            size,
            content_type,
            ..
        }) => {
            if !wanted(content_type) {
                if task.kind != KIND_THUMBNAILS {
                    return Prepared::Done;
                }
                // Dropped only when the backfill would not queue it again:
                // a stored type the set covers (re-detection differs, say
                // an older markup-less `.svg`) completes it instead.
                return match stored_type_covered(db, &task.hash).await {
                    Ok(true) => Prepared::Done,
                    Ok(false) => Prepared::Unrendered,
                    Err(e) => Prepared::Failed {
                        retryable: true,
                        error: format!("{e:#}"),
                    },
                };
            }
            let params = if let Some(model) = &model {
                match faces_params(db, task, model).await {
                    Ok(params) => params,
                    Err(e) => {
                        return Prepared::Failed {
                            retryable: true,
                            error: format!("{e:#}"),
                        };
                    }
                }
            } else {
                task.params.clone()
            };
            Prepared::Assign(Assignment {
                task_id: task.id,
                kind: task.kind.clone(),
                params,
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

/// A `faces` task's params: its model and, when the image already has
/// faces (another model's detection), those faces — the worker then only
/// aligns and embeds them (ADR 0020 decision 7), so every model's
/// embeddings belong to the same `face` rows.
async fn faces_params(
    db: &DatabaseConnection,
    task: &task::Model,
    model: &crate::face::FaceModel,
) -> Result<serde_json::Value, DbErr> {
    let stored = face::Entity::find()
        .filter(face::Column::Hash.eq(task.hash.clone()))
        .order_by_asc(face::Column::FaceIndex)
        .all(db)
        .await?;
    let faces = (!stored.is_empty()).then(|| stored.iter().map(stored_face).collect());
    let params = FacesParams {
        model_id: model.id.to_string(),
        model_version: model.version.to_string(),
        faces,
    };
    serde_json::to_value(params).map_err(|e| DbErr::Custom(e.to_string()))
}

fn stored_face(f: &face::Model) -> StoredFace {
    let mut landmarks = [[0.0f32; 2]; 5];
    for (i, point) in landmarks.iter_mut().enumerate() {
        *point = [
            f.landmarks.get(2 * i).copied().unwrap_or(0.0),
            f.landmarks.get(2 * i + 1).copied().unwrap_or(0.0),
        ];
    }
    StoredFace {
        bbox: BBox {
            x: f.bbox_x,
            y: f.bbox_y,
            w: f.bbox_w,
            h: f.bbox_h,
        },
        landmarks,
        score: f.score,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{runtime, test_db};

    /// A `faces` task of a model core does not know fails for good at once
    /// instead of retrying until the attempts cap.
    #[test]
    fn a_faces_task_of_an_unknown_model_fails_permanently() {
        runtime().block_on(async {
            let db = test_db().await;
            let now = chrono::Utc::now();
            let task = task::Model {
                id: crate::entity::new_id(),
                hash: b"assign-unknown-model".to_vec(),
                kind: KIND_FACES.into(),
                params: serde_json::json!({}),
                params_key: "nobody/0".into(),
                status: "leased".into(),
                lease_until: None,
                attempts: 1,
                next_attempt_at: now,
                last_error: None,
                created_at: now,
                worker_id: None,
            };
            match prepare(db, &task, &[]).await {
                Prepared::Failed { error, retryable } => {
                    assert!(!retryable, "{error}");
                    assert!(error.contains("nobody/0"), "{error}");
                }
                _ => panic!("expected a permanent failure"),
            }
        });
    }
}
