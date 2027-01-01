//! Task backfills for content stored before a kind existed
//! (`analyze_backfill` #121, `audio_meta_backfill` #99) or before a worker
//! announced its type (`thumbnails_backfill` #124): queue `kind` for every
//! referenced hash whose detected content type matches one of the `LIKE`
//! patterns (and is none of the excluded types) and that has no task of
//! that kind yet, in keyset pages.

use sea_orm::{DatabaseConnection, DbBackend, FromQueryResult, Statement, TransactionTrait};

use super::queue::{self, OnExisting};

/// Queue the backfills of a `serve` start: `analyze` and `audio_meta` once
/// (a done one stays done), the thumbnail backfill every time — it catches
/// what a pass around an announcement missed (#124).
pub async fn enqueue_at_start(db: &DatabaseConnection) -> anyhow::Result<()> {
    use anyhow::Context;
    for kind in [
        queue::KIND_ANALYZE_BACKFILL,
        queue::KIND_AUDIO_META_BACKFILL,
    ] {
        queue::enqueue_backfill(db, kind)
            .await
            .with_context(|| format!("queueing the {kind} task"))?;
    }
    super::thumbnail_types::queue_backfill(db)
        .await
        .context("queueing the thumbnail backfill")
}

/// Hashes enqueued per transaction.
pub(super) const PAGE: i64 = 500;

/// Queue `kind` for the matching hashes; returns how many were visited (an
/// unreferenced one is skipped, not queued).
pub(crate) async fn enqueue_missing(
    db: &DatabaseConnection,
    kind: &str,
    type_patterns: &[&str],
    excluded: &[&str],
) -> anyhow::Result<usize> {
    let (visited, _) = enqueue_missing_pages(db, kind, type_patterns, excluded, usize::MAX).await?;
    Ok(visited)
}

/// [`enqueue_missing`] for at most `max_pages` pages of [`PAGE`] hashes;
/// also returns whether it stopped at that limit. A later call starts over
/// and finds only what is still missing: every queued hash has its task.
pub(crate) async fn enqueue_missing_pages(
    db: &DatabaseConnection,
    kind: &str,
    type_patterns: &[&str],
    excluded: &[&str],
    max_pages: usize,
) -> anyhow::Result<(usize, bool)> {
    #[derive(FromQueryResult)]
    struct Hash {
        hash: Vec<u8>,
    }
    let patterns: Vec<String> = type_patterns.iter().map(|t| t.to_string()).collect();
    let excluded: Vec<String> = excluded.iter().map(|t| t.to_string()).collect();
    let mut after: Option<Vec<u8>> = None;
    let mut visited = 0;
    for _ in 0..max_pages {
        let page = Hash::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT DISTINCT hash FROM entry \
             WHERE hash IS NOT NULL AND content_type LIKE ANY($1) \
               AND content_type <> ALL($5) \
               AND ($2::bytea IS NULL OR hash > $2) \
               AND NOT EXISTS (SELECT 1 FROM task t \
                   WHERE t.hash = entry.hash AND t.kind = $4) \
             ORDER BY hash LIMIT $3",
            [
                patterns.clone().into(),
                after.clone().into(),
                PAGE.into(),
                kind.into(),
                excluded.clone().into(),
            ],
        ))
        .all(db)
        .await?;
        let Some(last) = page.last() else {
            return Ok((visited, false));
        };
        after = Some(last.hash.clone());
        visited += page.len();
        let txn = db.begin().await?;
        let hashes: Vec<&[u8]> = page.iter().map(|h| h.hash.as_slice()).collect();
        queue::lock_hashes(&txn, &hashes).await?;
        for hash in hashes {
            if crate::storage::lock_referenced(&txn, hash).await? {
                let params = serde_json::json!({});
                queue::enqueue(&txn, hash, kind, params, "", OnExisting::Keep).await?;
            }
        }
        txn.commit().await?;
        queue::wake();
        tokio::task::yield_now().await;
    }
    Ok((visited, true))
}
