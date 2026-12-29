//! A model added to `FACE_MODELS` (or made active) gets `faces` tasks for
//! every image already stored (ADR 0020 decision 7): the `face_backfill`
//! task, queued once per model at `serve` start, walks the distinct hashes
//! of thumbnailable entries in keyset pages. Images that already have faces
//! are assigned them, so the worker only embeds; images another model
//! already looked at and found no faces in are skipped (detection is
//! model-independent, so it would find none again).

use byteburrow_worker::api::THUMBNAIL_TYPES;
use sea_orm::{DatabaseConnection, DbBackend, FromQueryResult, Statement, TransactionTrait};

use super::FaceModel;
use crate::job::queue::{self, OnExisting};

/// Hashes enqueued per transaction.
const PAGE: i64 = 500;

/// Queue `model`'s `faces` task for every referenced image (but those
/// known to have no faces); returns how many hashes were visited.
pub async fn enqueue_all(db: &DatabaseConnection, model: &FaceModel) -> anyhow::Result<usize> {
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
               AND (EXISTS (SELECT 1 FROM face f WHERE f.hash = entry.hash) \
                    OR NOT EXISTS (SELECT 1 FROM task t WHERE t.hash = entry.hash \
                        AND t.kind = $4 AND t.status = 'done' AND t.params_key <> $5)) \
             ORDER BY hash LIMIT $3",
            [
                types.clone().into(),
                after.clone().into(),
                PAGE.into(),
                queue::KIND_FACES.into(),
                model.key().into(),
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
                queue::enqueue_faces(&txn, hash, model, OnExisting::RearmFailed).await?;
            }
        }
        txn.commit().await?;
        queue::wake();
        tokio::task::yield_now().await;
    }
    Ok(visited)
}
