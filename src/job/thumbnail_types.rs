//! Which content gets `thumbnails` (#124, ADR 0010): the types the workers'
//! `thumbnails` op renders, as they announced them in their hello —
//! patterns, an exact `type/subtype` or a whole `type/*` (`api::
//! is_type_pattern`) — never a list core and worker share.
//!
//! - Each hello's announcement is stored in `worker.thumbnail_types`, so the
//!   rule holds while no worker is connected. The **effective set** is the
//!   union over every worker row (a revoked worker's row, and its types,
//!   are gone); while no worker has announced any type it is
//!   [`DEFAULT_TYPES`] — what a worker rendered before #124.
//! - Core queues `thumbnails` for content whose detected type the effective
//!   set covers, a playlist never (text naming other files, `api::
//!   is_playlist`), and assigns a task only to a worker that announced the
//!   content's type (`queue::claim_for_worker`, `web::worker::assign`).
//! - A hello announcing a pattern the effective set did not cover queues a
//!   `thumbnails_backfill` task for it (params key = the pattern, re-armed
//!   each time it is new again): core's runner then queues `thumbnails`
//!   for every stored content of that type that has none, and re-arms a
//!   settled (`done`/`failed`) one whose content has no thumbnail — say a
//!   task settled unrendered while no worker announced the type.
//! - A writer reads the effective set under a shared transaction lock
//!   ([`wanted`]), a hello records its announcement and queues its
//!   backfills under the exclusive one ([`announce`]): a write that read
//!   the old set commits before the announcement does, so the backfill
//!   (queued in the same commit) finds its content; one after reads the
//!   new set.

use byteburrow_worker::api::{is_playlist, type_matches};
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, DbErr, FromQueryResult, Statement,
    TransactionTrait,
};
use serde_json::json;

use super::queue::{self, OnExisting};

/// The effective set while no worker announced a type: the raster formats
/// and audio cover art the worker rendered before #124.
pub const DEFAULT_TYPES: [&str; 7] = [
    "image/jpeg",
    "image/png",
    "image/webp",
    "image/gif",
    "image/tiff",
    "image/bmp",
    "audio/*",
];

/// The effective set: every worker's announced patterns, or
/// [`DEFAULT_TYPES`] while none announced any.
pub async fn effective<C: ConnectionTrait>(db: &C) -> Result<Vec<String>, DbErr> {
    #[derive(FromQueryResult)]
    struct Pattern {
        pattern: String,
    }
    let rows = Pattern::find_by_statement(Statement::from_string(
        DbBackend::Postgres,
        "SELECT DISTINCT unnest(thumbnail_types) AS pattern FROM worker ORDER BY 1",
    ))
    .all(db)
    .await?;
    Ok(match rows.is_empty() {
        true => DEFAULT_TYPES.iter().map(|t| t.to_string()).collect(),
        false => rows.into_iter().map(|r| r.pattern).collect(),
    })
}

/// Whether `patterns` cover content of `content_type`.
pub fn covers(patterns: &[String], content_type: &str) -> bool {
    !is_playlist(content_type) && patterns.iter().any(|p| type_matches(p, content_type))
}

/// Whether content of `content_type` gets `thumbnails` now — read under
/// the shared announcement lock, held until the caller's transaction ends.
pub async fn wanted<C: ConnectionTrait>(db: &C, content_type: &str) -> Result<bool, DbErr> {
    announcement_lock(db, "pg_advisory_xact_lock_shared").await?;
    Ok(covers(&effective(db).await?, content_type))
}

/// The transaction-scoped advisory lock ordering writers ([`wanted`],
/// shared) against an announcement ([`announce`], exclusive).
async fn announcement_lock<C: ConnectionTrait>(db: &C, function: &str) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_string(
        DbBackend::Postgres,
        format!("SELECT {function}(hashtextextended('byteburrow.thumbnail_types', 0))"),
    ))
    .await?;
    Ok(())
}

/// The SQL `LIKE` pattern matching what `pattern` covers (`audio/*` →
/// `audio/%`; `_`, `%` and `\` taken literally).
pub fn like_pattern(pattern: &str) -> String {
    let (exact, whole) = match pattern.strip_suffix("/*") {
        Some(kind) => (kind, true),
        None => (pattern, false),
    };
    let mut out = String::with_capacity(pattern.len() + 2);
    for c in exact.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    if whole {
        out.push_str("/%");
    }
    out
}

/// The patterns of `announced` that `before` (the effective set before the
/// hello) did not cover: an exact type no pattern matched, a `type/*` not
/// announced as such.
pub fn newly_announced(before: &[String], announced: &[String]) -> Vec<String> {
    announced
        .iter()
        .filter(|p| match p.ends_with("/*") {
            true => !before.contains(p),
            false => !before.iter().any(|b| type_matches(b, p)),
        })
        .cloned()
        .collect()
}

/// Record a hello's announcement and queue a backfill for each pattern the
/// effective set did not cover before. Returns the new patterns.
pub async fn announce(
    db: &DatabaseConnection,
    worker_id: uuid::Uuid,
    kinds: &[&str],
    announced: &[String],
) -> anyhow::Result<Vec<String>> {
    let txn = db.begin().await?;
    announcement_lock(&txn, "pg_advisory_xact_lock").await?;
    let before = effective(&txn).await?;
    crate::auth::worker::announce(&txn, worker_id, kinds, announced).await?;
    let new = newly_announced(&before, announced);
    for pattern in &new {
        queue::enqueue(
            &txn,
            &[],
            queue::KIND_THUMBNAILS_BACKFILL,
            json!({}),
            pattern,
            OnExisting::Rearm,
        )
        .await?;
    }
    txn.commit().await?;
    if !new.is_empty() {
        queue::wake();
    }
    Ok(new)
}

/// The `thumbnails_backfill` task of `pattern`: queue `thumbnails` for
/// every referenced content of a type it covers that has none, and re-arm
/// the settled ones whose content has no thumbnail — unless no worker
/// announces it any more. Returns how many hashes were visited.
pub async fn backfill(db: &DatabaseConnection, pattern: &str) -> anyhow::Result<usize> {
    let current = effective(db).await?;
    if !newly_announced(&current, &[pattern.to_string()]).is_empty() {
        tracing::info!(
            pattern,
            "No worker announces the type any more; no backfill"
        );
        return Ok(0);
    }
    let like = [like_pattern(pattern)];
    let like: Vec<&str> = like.iter().map(String::as_str).collect();
    let playlists = byteburrow_worker::api::PLAYLIST_TYPES;
    let visited =
        super::backfill::enqueue_missing(db, queue::KIND_THUMBNAILS, &like, &playlists).await?;
    let rearmed = rearm_unrendered(db, like[0], &playlists).await?;
    if rearmed > 0 {
        tracing::info!(
            pattern,
            rearmed,
            "Re-armed settled thumbnails without output"
        );
    }
    Ok(visited + rearmed)
}

/// Re-arm the settled (`done`/`failed`) `thumbnails` tasks of content of a
/// type matching `like` (none of `excluded`) that has no thumbnail, in
/// keyset pages; each page under the hash locks, and only for content
/// still referenced — so a concurrent GC never leaves a re-armed task
/// behind, as in `backfill::enqueue_missing`. Returns how many were
/// re-armed.
async fn rearm_unrendered(
    db: &DatabaseConnection,
    like: &str,
    excluded: &[&str],
) -> anyhow::Result<usize> {
    #[derive(FromQueryResult)]
    struct Hash {
        hash: Vec<u8>,
    }
    const UNRENDERED: &str = "kind = $1 AND status IN ('done', 'failed') \
        AND NOT EXISTS (SELECT 1 FROM thumbnail th WHERE th.hash = task.hash)";
    let excluded: Vec<String> = excluded.iter().map(|t| t.to_string()).collect();
    let mut after: Option<Vec<u8>> = None;
    let mut rearmed = 0;
    loop {
        let page = Hash::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "SELECT hash FROM task WHERE {UNRENDERED} \
                   AND ($2::bytea IS NULL OR hash > $2) \
                   AND EXISTS (SELECT 1 FROM entry e WHERE e.hash = task.hash \
                       AND e.content_type LIKE $3 AND e.content_type <> ALL($4)) \
                 ORDER BY hash LIMIT $5"
            ),
            [
                queue::KIND_THUMBNAILS.into(),
                after.clone().into(),
                like.into(),
                excluded.clone().into(),
                super::backfill::PAGE.into(),
            ],
        ))
        .all(db)
        .await?;
        let Some(last) = page.last() else { break };
        after = Some(last.hash.clone());
        let txn = db.begin().await?;
        let hashes: Vec<&[u8]> = page.iter().map(|h| h.hash.as_slice()).collect();
        queue::lock_hashes(&txn, &hashes).await?;
        let mut referenced: Vec<Vec<u8>> = Vec::with_capacity(hashes.len());
        for hash in hashes {
            if crate::storage::lock_referenced(&txn, hash).await? {
                referenced.push(hash.to_vec());
            }
        }
        let done = txn
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                format!(
                    "UPDATE task SET status = 'pending', attempts = 0, \
                         next_attempt_at = now(), last_error = NULL, lease_until = NULL \
                     WHERE {UNRENDERED} AND hash = ANY($2)"
                ),
                [queue::KIND_THUMBNAILS.into(), referenced.into()],
            ))
            .await?
            .rows_affected();
        txn.commit().await?;
        rearmed += done as usize;
        if done > 0 {
            queue::wake();
        }
        tokio::task::yield_now().await;
    }
    Ok(rearmed)
}

#[cfg(test)]
mod tests;
