//! A worker's `analyze` result (#121): the dominant colours go to
//! `meta.custom.colors`, the LLM keywords replace `meta.keywords`. Other
//! `meta` data — tags, EXIF, the face contact array — is never touched;
//! keywords the result does not carry (the LLM failed) keep the stored ones,
//! and no colours (undecodable content) keep the stored colours.
//!
//! [`backfill`] queues `analyze` for the images stored before it existed.

use byteburrow_worker::api::{AnalyzeResult, COLORS_CUSTOM_KEY, THUMBNAIL_TYPES};
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, FromQueryResult, Statement, TransactionTrait,
    Value,
};
use uuid::Uuid;

use super::queue::{self, OnExisting};

/// Hashes enqueued per transaction by [`backfill`].
const BACKFILL_PAGE: i64 = 500;

/// Queue `analyze` for every referenced image (the thumbnail types) that
/// has no `analyze` task, in keyset pages; returns how many hashes were
/// visited (an unreferenced one is skipped, not queued). Like the face
/// backfill (`face::backfill`).
pub async fn backfill(db: &DatabaseConnection) -> anyhow::Result<usize> {
    #[derive(FromQueryResult)]
    struct Hash {
        hash: Vec<u8>,
    }
    let types: Vec<String> = THUMBNAIL_TYPES.iter().map(|t| t.to_string()).collect();
    let mut after: Option<Vec<u8>> = None;
    let mut visited = 0;
    loop {
        let page = Hash::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT DISTINCT hash FROM entry \
             WHERE hash IS NOT NULL AND content_type = ANY($1) \
               AND ($2::bytea IS NULL OR hash > $2) \
               AND NOT EXISTS (SELECT 1 FROM task t \
                   WHERE t.hash = entry.hash AND t.kind = $4) \
             ORDER BY hash LIMIT $3",
            [
                types.clone().into(),
                after.clone().into(),
                BACKFILL_PAGE.into(),
                queue::KIND_ANALYZE.into(),
            ],
        ))
        .all(db)
        .await?;
        let Some(last) = page.last() else { break };
        after = Some(last.hash.clone());
        visited += page.len();
        let txn = db.begin().await?;
        let hashes: Vec<&[u8]> = page.iter().map(|h| h.hash.as_slice()).collect();
        queue::lock_hashes(&txn, &hashes).await?;
        for hash in hashes {
            if crate::storage::lock_referenced(&txn, hash).await? {
                queue::enqueue(
                    &txn,
                    hash,
                    queue::KIND_ANALYZE,
                    serde_json::json!({}),
                    "",
                    OnExisting::Keep,
                )
                .await?;
            }
        }
        txn.commit().await?;
        queue::wake();
        tokio::task::yield_now().await;
    }
    Ok(visited)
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
