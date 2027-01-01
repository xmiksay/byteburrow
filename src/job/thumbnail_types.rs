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
//!   decommissioned one's lapse after the window —; while no such worker
//!   announced any type it is [`DEFAULT_TYPES`] — what a worker rendered
//!   before #124.
//! - Core queues `thumbnails` for content whose detected type the effective
//!   set covers, a playlist never (text naming other files, `api::
//!   is_playlist`), and assigns a task only to a worker that announced the
//!   content's type (`queue::claim_for_worker`, `web::worker::assign`); a
//!   task whose content no announced type covers any more is dropped
//!   (`queue::discard`), so it has no row until a type covers it again.
//! - The **backfill** (`thumbnails_backfill`, [`backfill`]) queues
//!   `thumbnails` for every stored content of a type the effective set
//!   covers that has none. It is idempotent and runs when a hello announces
//!   a pattern no worker seen within the window announced, once more
//!   [`AGAIN_SECS`] later, and at every `serve` start. No write waits for a
//!   hello: a write that read the set just before an announcement, or a
//!   task dropped just after the first pass, is caught by a later pass.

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

/// How long a worker's announcement counts after it was last seen: long
/// enough for an upgrade or a week's outage, so content stored meanwhile
/// is still queued for it.
pub const ANNOUNCEMENT_DAYS: i32 = 7;

/// The delay of the backfill's second pass after an announcement.
pub const AGAIN_SECS: i64 = 600;

/// The `thumbnails_backfill` params key of the delayed pass (the one due
/// now has `""`).
pub const AGAIN_KEY: &str = "again";

/// An SQL expression: the sorted, distinct patterns announced by the
/// workers seen within [`ANNOUNCEMENT_DAYS`] (`text[]`, empty for none).
pub fn announced_sql() -> String {
    format!(
        "SELECT coalesce(array_agg(DISTINCT p ORDER BY p), '{{}}') \
         FROM worker, unnest(thumbnail_types) p \
         WHERE last_seen_at > now() - make_interval(days => {ANNOUNCEMENT_DAYS})"
    )
}

/// The patterns announced by the workers seen within the window, without
/// the default.
pub async fn announced<C: ConnectionTrait>(db: &C) -> Result<Vec<String>, DbErr> {
    #[derive(FromQueryResult)]
    struct Announced {
        types: Vec<String>,
    }
    let row = Announced::find_by_statement(Statement::from_string(
        DbBackend::Postgres,
        format!("SELECT ({}) AS types", announced_sql()),
    ))
    .one(db)
    .await?;
    Ok(row.map(|r| r.types).unwrap_or_default())
}

/// The effective set of the `announced` patterns: them, or [`DEFAULT_TYPES`]
/// while there are none.
pub fn or_default(announced: Vec<String>) -> Vec<String> {
    match announced.is_empty() {
        true => DEFAULT_TYPES.iter().map(|t| t.to_string()).collect(),
        false => announced,
    }
}

/// The effective set: the patterns announced by the workers seen within
/// [`ANNOUNCEMENT_DAYS`], or [`DEFAULT_TYPES`] while they announced none.
pub async fn effective<C: ConnectionTrait>(db: &C) -> Result<Vec<String>, DbErr> {
    Ok(or_default(announced(db).await?))
}

/// Whether `patterns` cover content of `content_type`.
pub fn covers(patterns: &[String], content_type: &str) -> bool {
    !is_playlist(content_type) && patterns.iter().any(|p| type_matches(p, content_type))
}

/// Whether the effective set covers a stored `content_type` of an entry
/// holding `hash` — what the backfill matches on.
pub async fn stored_type_covered<C: ConnectionTrait>(db: &C, hash: &[u8]) -> Result<bool, DbErr> {
    #[derive(FromQueryResult)]
    struct Type {
        content_type: String,
    }
    let types = Type::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT DISTINCT content_type FROM entry \
         WHERE hash = $1 AND content_type IS NOT NULL",
        [hash.to_vec().into()],
    ))
    .all(db)
    .await?;
    let effective = effective(db).await?;
    Ok(types.iter().any(|t| covers(&effective, &t.content_type)))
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

/// The patterns of `announced` that `before` (what the workers seen within
/// the window announced before the hello — never the default) did not
/// cover: an exact type no pattern matched, a `type/*` not announced as
/// such.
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

/// Record a hello's announcement and, when it has a new pattern
/// ([`newly_announced`]), queue the backfill due now and its delayed pass,
/// in one commit. Returns the new patterns.
pub async fn announce(
    db: &DatabaseConnection,
    worker_id: uuid::Uuid,
    kinds: &[&str],
    types: &[String],
) -> anyhow::Result<Vec<String>> {
    let txn = db.begin().await?;
    let before = announced(&txn).await?;
    crate::auth::worker::announce(&txn, worker_id, kinds, types).await?;
    let new = newly_announced(&before, types);
    if !new.is_empty() {
        queue_backfill(&txn).await?;
        let kind = queue::KIND_THUMBNAILS_BACKFILL;
        let again = OnExisting::Rearm;
        queue::enqueue_delayed(&txn, &[], kind, json!({}), AGAIN_KEY, again, AGAIN_SECS).await?;
    }
    txn.commit().await?;
    if !new.is_empty() {
        queue::wake();
    }
    Ok(new)
}

/// Queue the backfill due now (re-armed when it ran before) — a hello's
/// new pattern and every `serve` start.
pub async fn queue_backfill<C: ConnectionTrait>(db: &C) -> Result<(), DbErr> {
    let kind = queue::KIND_THUMBNAILS_BACKFILL;
    queue::enqueue(db, &[], kind, json!({}), "", OnExisting::Rearm).await
}

/// Pages of hashes one run of the backfill visits before it re-queues
/// itself, so the runner's other due tasks get their turn on a large
/// library (`TASK_CONCURRENCY` 1).
pub const BACKFILL_PAGES: usize = 10;

/// The `thumbnails_backfill` task `key`: [`backfill_pages`] within
/// [`BACKFILL_PAGES`].
pub async fn backfill(db: &DatabaseConnection, key: &str) -> anyhow::Result<usize> {
    backfill_pages(db, key, BACKFILL_PAGES).await
}

/// Queue `thumbnails` for the referenced content of a type the effective
/// set covers (playlists excepted) that has no such task, at most
/// `max_pages` pages of it; with more left, re-queue the pass `key` due now
/// — behind the tasks already due — to continue where the queued hashes
/// end. Returns how many hashes were visited.
pub async fn backfill_pages(
    db: &DatabaseConnection,
    key: &str,
    max_pages: usize,
) -> anyhow::Result<usize> {
    let like: Vec<String> = effective(db)
        .await?
        .iter()
        .map(|p| like_pattern(p))
        .collect();
    let like: Vec<&str> = like.iter().map(String::as_str).collect();
    let playlists = byteburrow_worker::api::PLAYLIST_TYPES;
    let kind = queue::KIND_THUMBNAILS;
    let (visited, more) =
        super::backfill::enqueue_missing_pages(db, kind, &like, &playlists, max_pages).await?;
    if more {
        let pass = queue::KIND_THUMBNAILS_BACKFILL;
        queue::enqueue(db, &[], pass, json!({}), key, OnExisting::Rearm).await?;
        queue::wake();
    }
    Ok(visited)
}

#[cfg(test)]
mod tests;
