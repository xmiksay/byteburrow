//! A worker's `analyze` result (#121): the dominant colours go to
//! `meta.custom.colors`, the LLM keywords replace `meta.keywords`. Other
//! `meta` data — tags, EXIF, the face contact array — is never touched;
//! keywords the result does not carry (the LLM failed) keep the stored ones,
//! and no colours (undecodable content) keep the stored colours.
//!
//! [`backfill`] queues `analyze` for the images stored before it existed.

use byteburrow_worker::api::{AnalyzeResult, COLORS_CUSTOM_KEY, THUMBNAIL_TYPES};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait, Value};
use uuid::Uuid;

use super::queue;

/// Queue `analyze` for every referenced image (the thumbnail types) that
/// has no `analyze` task; returns how many hashes were visited. Like the
/// face backfill (`face::backfill`).
pub async fn backfill(db: &DatabaseConnection) -> anyhow::Result<usize> {
    super::backfill::enqueue_missing(db, queue::KIND_ANALYZE, &THUMBNAIL_TYPES, &[]).await
}

/// Store `result` for `hash` and complete the task `leased` (task id,
/// worker id) in one transaction, under the hash lock and only while an
/// entry still references the content (like [`super::metadata::store`]).
/// `false` when the worker no longer holds the task: nothing is stored.
pub(crate) async fn store(
    db: &DatabaseConnection,
    hash: &[u8],
    result: &AnalyzeResult,
    (task_id, worker_id): (Uuid, Uuid),
) -> anyhow::Result<bool> {
    let txn = db.begin().await?;
    if crate::storage::lock_referenced(&txn, hash).await? {
        persist(&txn, hash, result).await?;
    }
    if !queue::complete_for_worker(&txn, task_id, worker_id).await? {
        return Ok(false);
    }
    txn.commit().await?;
    Ok(true)
}

async fn persist<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    result: &AnalyzeResult,
) -> anyhow::Result<()> {
    if result.colors.is_empty() && result.keywords.is_none() {
        return Ok(());
    }
    let patch = if result.colors.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::json!({ COLORS_CUSTOM_KEY: result.colors })
    };
    let keywords = if result.keywords.is_some() {
        "$3"
    } else {
        "meta.keywords"
    };
    // `custom` must be an object; a corrupt non-object is replaced.
    let sql = format!(
        "INSERT INTO meta (hash, tags, keywords, custom) VALUES ($1, '{{}}', $3, $2) \
         ON CONFLICT (hash) DO UPDATE SET keywords = {keywords}, \
             custom = CASE WHEN jsonb_typeof(meta.custom) = 'object' \
                 THEN meta.custom ELSE '{{}}'::jsonb END || $2"
    );
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [
            hash.to_vec().into(),
            patch.into(),
            Value::from(result.keywords.clone().unwrap_or_default()),
        ],
    ))
    .await?;
    Ok(())
}
