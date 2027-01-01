//! Which content gets `thumbnails` (#124, ADR 0010): the types the workers'
//! `thumbnails` op renders, as they announced them in their hello —
//! patterns, an exact `type/subtype` or a whole `type/*` (`api::
//! is_type_pattern`) — never a list core and worker share.
//!
//! - Each hello's announcement is stored in `worker.thumbnail_types`, so the
//!   rule holds while no worker is connected. The **effective set** is the
//!   union over the workers seen (`last_seen_at`) within
//!   [`ANNOUNCEMENT_DAYS`] — a connected worker refreshes it every
//!   keepalive; a revoked worker's row, and its types, are gone; a
//!   decommissioned one's lapse after the window, so its types' tasks stop
//!   waiting for it (a worker then settles them unrendered) —; while no
//!   such worker announced any type it is [`DEFAULT_TYPES`] — what a worker
//!   rendered before #124.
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
//! - No write waits for a hello. A writer reads the effective set holding
//!   a shared transaction-scoped advisory lock ([`wanted`]) that nothing
//!   takes exclusively: it only marks the transactions that read the set.
//!   [`announce`] records the announcement and queues the backfill in one
//!   commit; the backfill ([`backfill`]) first waits until every
//!   transaction that began before it and holds the marker has ended
//!   ([`wait_for_writers`]). A write that read the old set is one of them,
//!   so the backfill's scan sees its content; a write that reads the set
//!   after the announcement committed reads the new one (transactions are
//!   READ COMMITTED: each statement sees every earlier commit).

use std::time::Duration;

use byteburrow_worker::api::{is_playlist, type_matches};
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, DbErr, FromQueryResult, Statement,
    TransactionTrait, prelude::DateTimeUtc,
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

/// How long a worker's announcement counts after it was last seen: long
/// enough for an upgrade or a week's outage, so content stored meanwhile
/// is still queued for it.
pub const ANNOUNCEMENT_DAYS: i32 = 7;

/// The effective set: the patterns announced by the workers seen within
/// [`ANNOUNCEMENT_DAYS`], or [`DEFAULT_TYPES`] while they announced none.
pub async fn effective<C: ConnectionTrait>(db: &C) -> Result<Vec<String>, DbErr> {
    #[derive(FromQueryResult)]
    struct Pattern {
        pattern: String,
    }
    let rows = Pattern::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT DISTINCT unnest(thumbnail_types) AS pattern FROM worker \
         WHERE last_seen_at > now() - make_interval(days => $1) ORDER BY 1",
        [ANNOUNCEMENT_DAYS.into()],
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

/// Whether content of `content_type` gets `thumbnails` now — read holding
/// the writers' marker lock until the caller's transaction ends.
pub async fn wanted<C: ConnectionTrait>(db: &C, content_type: &str) -> Result<bool, DbErr> {
    db.execute_raw(Statement::from_string(
        DbBackend::Postgres,
        format!("SELECT pg_advisory_xact_lock_shared({MARKER_CLASS}, {MARKER_OBJ})"),
    ))
    .await?;
    Ok(covers(&effective(db).await?, content_type))
}

/// The two-key advisory lock marking a transaction that read the effective
/// set ([`wanted`]); only ever taken shared, so it never blocks anyone.
const MARKER_CLASS: i32 = 0x6262_7468; // "bbth"
const MARKER_OBJ: i32 = 124;

/// Whether a transaction that began before `since` holds the writers'
/// marker lock (one of this role's sessions: `pg_stat_activity` shows the
/// start of no other role's transactions).
pub async fn writers_before<C: ConnectionTrait>(db: &C, since: DateTimeUtc) -> Result<bool, DbErr> {
    #[derive(FromQueryResult)]
    struct Found {
        found: bool,
    }
    let found = Found::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "/* thumbnail_types.wait */ SELECT EXISTS (SELECT 1 FROM pg_locks l \
               JOIN pg_stat_activity a ON a.pid = l.pid \
               WHERE l.locktype = 'advisory' AND l.granted \
                 AND l.database = (SELECT oid FROM pg_database \
                                   WHERE datname = current_database()) \
                 AND l.classid = {MARKER_CLASS}::oid AND l.objid = {MARKER_OBJ}::oid \
                 AND l.objsubid = 2 AND a.xact_start < $1) AS found"
        ),
        [since.into()],
    ))
    .one(db)
    .await?;
    Ok(found.is_some_and(|f| f.found))
}

/// Wait until every transaction that began before now and read the
/// effective set ([`wanted`]) has ended. Later ones are not waited for, so
/// a steady stream of writes never holds it up.
pub async fn wait_for_writers(db: &DatabaseConnection) -> Result<(), DbErr> {
    #[derive(FromQueryResult)]
    struct Now {
        now: DateTimeUtc,
    }
    let since = Now::find_by_statement(Statement::from_string(
        DbBackend::Postgres,
        "SELECT now() AS now",
    ))
    .one(db)
    .await?
    .ok_or_else(|| DbErr::RecordNotFound("now()".into()))?
    .now;
    let mut logged = false;
    while writers_before(db, since).await? {
        if !logged {
            tracing::info!("Waiting for writes that read the old thumbnail types");
            logged = true;
        }
        tokio::time::sleep(WRITERS_POLL).await;
    }
    Ok(())
}

/// How often [`wait_for_writers`] looks again.
const WRITERS_POLL: Duration = Duration::from_millis(200);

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
/// effective set did not cover before, in one commit — waiting for no
/// writer (the backfill waits instead). Returns the new patterns.
pub async fn announce(
    db: &DatabaseConnection,
    worker_id: uuid::Uuid,
    kinds: &[&str],
    announced: &[String],
) -> anyhow::Result<Vec<String>> {
    let txn = db.begin().await?;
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

/// The `thumbnails_backfill` task of `pattern`: once the writes that may
/// have read the set without it ended ([`wait_for_writers`]), queue
/// `thumbnails` for every referenced content of a type it covers that has
/// none, and re-arm the settled ones whose content has no thumbnail —
/// unless no worker announces it any more. Returns how many hashes were
/// visited.
pub async fn backfill(db: &DatabaseConnection, pattern: &str) -> anyhow::Result<usize> {
    let current = effective(db).await?;
    if !newly_announced(&current, &[pattern.to_string()]).is_empty() {
        tracing::info!(
            pattern,
            "No worker announces the type any more; no backfill"
        );
        return Ok(0);
    }
    wait_for_writers(db).await?;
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
