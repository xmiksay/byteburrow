//! Matching in SQL (ADR 0020 decisions 4, 5): for each machine-decided face
//! (not confirmed, not pinned) of the active model, Postgres returns the
//! two contacts whose nearest *confirmed* exemplar of the same model is
//! closest (exact cosine over the model's exemplars — confirmed faces are
//! few); [`crate::face_match::decide`] makes the call. A suggestion sets
//! `contact_id` with `confirmed = false` and takes the face out of its
//! cluster.
//!
//! The re-match runs over the candidates in keyset pages of `batch` faces,
//! so memory stays bounded by the batch whatever the library size.

use std::collections::BTreeSet;

use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, FromQueryResult, Statement};
use uuid::Uuid;

use super::{FaceModel, sync_face_meta};
use crate::face_match::{FaceMatch, MatchParams, decide};

/// Which candidates to decide.
#[derive(Debug, Clone, Copy)]
pub enum Selection<'a> {
    /// These faces (those of them still machine-decided).
    Ids(&'a [Uuid]),
    /// The next `limit` candidates by id after the given one.
    After(Option<Uuid>, u64),
}

/// One candidate and what the rule decides for it.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub face_id: Uuid,
    pub hash: Vec<u8>,
    /// Its current suggestion.
    pub current: Option<Uuid>,
    pub decided: Option<FaceMatch>,
}

const CANDIDATES: &str = "\
WITH q AS (
    SELECT f.id, f.hash, f.contact_id, e.embedding
    FROM face f
    JOIN face_embedding e ON e.face_id = f.id AND e.model_id = $1 AND e.model_version = $2
    WHERE NOT f.confirmed AND NOT f.pinned
      AND ($3::uuid[] IS NULL OR f.id = ANY($3))
      AND ($4::uuid IS NULL OR f.id > $4)
    ORDER BY f.id
    LIMIT $5
)
SELECT q.id AS face_id, q.hash, q.contact_id AS current, b.contact_id AS best, b.sim
FROM q
LEFT JOIN LATERAL (
    SELECT x.contact_id, max(1 - (xe.embedding <=> q.embedding))::real AS sim
    FROM face_embedding xe
    JOIN face x ON x.id = xe.face_id
    WHERE xe.model_id = $1 AND xe.model_version = $2
      AND x.confirmed AND x.contact_id IS NOT NULL
    GROUP BY x.contact_id
    ORDER BY sim DESC, x.contact_id
    LIMIT 2
) b ON true
ORDER BY q.id, b.sim DESC NULLS LAST, b.contact_id";

/// Decide the candidates `selection` picks, in id order.
pub async fn decisions<C: ConnectionTrait>(
    db: &C,
    model: &FaceModel,
    params: MatchParams,
    selection: Selection<'_>,
) -> Result<Vec<Decision>, DbErr> {
    #[derive(FromQueryResult)]
    struct Row {
        face_id: Uuid,
        hash: Vec<u8>,
        current: Option<Uuid>,
        best: Option<Uuid>,
        sim: Option<f32>,
    }
    let (ids, after, limit) = match selection {
        Selection::Ids(ids) => (Some(ids.to_vec()), None, i64::MAX),
        Selection::After(after, limit) => (None, after, i64::try_from(limit).unwrap_or(i64::MAX)),
    };
    let rows = Row::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        CANDIDATES,
        [
            model.id.into(),
            model.version.into(),
            ids.into(),
            after.into(),
            limit.into(),
        ],
    ))
    .all(db)
    .await?;

    let mut out: Vec<Decision> = Vec::new();
    let mut ranked: Vec<(Uuid, f32)> = Vec::new();
    let flush = |out: &mut Vec<Decision>, ranked: &mut Vec<(Uuid, f32)>| {
        if let Some(last) = out.last_mut() {
            last.decided = decide(ranked, params);
        }
        ranked.clear();
    };
    for row in rows {
        if out.last().map(|d| d.face_id) != Some(row.face_id) {
            flush(&mut out, &mut ranked);
            out.push(Decision {
                face_id: row.face_id,
                hash: row.hash,
                current: row.current,
                decided: None,
            });
        }
        if let (Some(contact), Some(sim)) = (row.best, row.sim) {
            ranked.push((contact, sim));
        }
    }
    flush(&mut out, &mut ranked);
    Ok(out)
}

/// What applying decisions changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    pub assigned: usize,
    pub cleared: usize,
    pub unchanged: usize,
}

/// Write the decisions that differ from the current suggestion (still only
/// on machine-decided faces) and resync the touched files' meta
/// (`create_meta`: see [`sync_face_meta`]).
pub async fn apply<C: ConnectionTrait>(
    db: &C,
    decisions: &[Decision],
    create_meta: bool,
) -> Result<Applied, DbErr> {
    let mut applied = Applied::default();
    let mut hashes = BTreeSet::new();
    for d in decisions {
        let new = d.decided.map(|m| m.contact_id);
        if new == d.current {
            applied.unchanged += 1;
            continue;
        }
        if new.is_some() {
            applied.assigned += 1;
        } else {
            applied.cleared += 1;
        }
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE face SET contact_id = $2, cluster_id = NULL \
             WHERE id = $1 AND NOT confirmed AND NOT pinned",
            [d.face_id.into(), new.into()],
        ))
        .await?;
        hashes.insert(d.hash.clone());
    }
    for hash in &hashes {
        sync_face_meta(db, hash, create_meta).await?;
    }
    Ok(applied)
}

/// Summary of a re-match pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RematchOutcome {
    /// Candidates examined.
    pub considered: usize,
    pub assigned: usize,
    pub cleared: usize,
    pub unchanged: usize,
    /// Keyset pages read.
    pub batches: usize,
}

impl std::fmt::Display for RematchOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} considered in {} batches, {} assigned, {} cleared, {} unchanged",
            self.considered, self.batches, self.assigned, self.cleared, self.unchanged
        )
    }
}

/// Re-decide every machine-decided face of `model` against the current
/// exemplars, `batch` faces at a time (keyset on the face id). Confirmed and
/// pinned faces are never touched. Withdrawn suggestions make faces unknown
/// again, so clustering is queued then.
pub async fn rematch(
    db: &DatabaseConnection,
    model: &FaceModel,
    params: MatchParams,
    batch: u64,
) -> anyhow::Result<RematchOutcome> {
    let mut outcome = RematchOutcome::default();
    let mut after = None;
    loop {
        let page = decisions(db, model, params, Selection::After(after, batch.max(1))).await?;
        let Some(last) = page.last() else { break };
        after = Some(last.face_id);
        outcome.batches += 1;
        outcome.considered += page.len();
        let applied = apply(db, &page, false).await?;
        outcome.assigned += applied.assigned;
        outcome.cleared += applied.cleared;
        outcome.unchanged += applied.unchanged;
        // Give the runner's single-threaded runtime a turn between pages.
        tokio::task::yield_now().await;
    }
    if outcome.cleared > 0 {
        crate::job::queue::enqueue_face_cluster(db).await?;
        crate::job::queue::wake();
    }
    if outcome.assigned + outcome.cleared > 0 {
        tracing::info!(%outcome, "Face re-match changed suggestions");
    }
    Ok(outcome)
}
