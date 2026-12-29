//! Matching in SQL (ADR 0020 decisions 4, 5): for each machine-decided face
//! (not confirmed, not pinned) of the active model, Postgres finds the
//! nearest *confirmed* exemplar of the same model, then the nearest one of
//! a different contact — two kNN lookups through the model's partial HNSW
//! index (an iterative scan walks past the unconfirmed rows), so a pass
//! costs O(candidates × log exemplars), not a scan of every exemplar per
//! candidate. [`crate::face_match::decide`] makes the call on those two. A
//! suggestion sets `contact_id` with `confirmed = false` and takes the face
//! out of its cluster.
//!
//! The re-match runs over the candidates in keyset pages of `batch` faces,
//! so memory stays bounded by the batch whatever the library size.

use std::collections::BTreeSet;

use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, DbErr, FromQueryResult, Statement,
    TransactionSession, TransactionTrait,
};
use uuid::Uuid;

use super::index::indexed_expr;
use super::{FaceModel, model_literals, sync_face_meta};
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

/// The candidates with their nearest exemplar and the nearest of another
/// contact. The model identity is literal (see [`model_literals`]) and the
/// distance is over the indexed expression, so the partial index serves
/// both lookups.
fn candidates_sql(model: &FaceModel) -> anyhow::Result<String> {
    let (id, version) = model_literals(model)?;
    let nearest = |other: &str| {
        format!(
            "SELECT x.contact_id, (1 - ({xe} <=> {qe}))::real AS sim
             FROM face_embedding xe JOIN face x ON x.id = xe.face_id
             WHERE xe.model_id = {id} AND xe.model_version = {version}
               AND x.confirmed AND x.contact_id IS NOT NULL{other}
             ORDER BY {xe} <=> {qe}
             LIMIT 1",
            xe = indexed_expr(model, "xe.embedding"),
            qe = indexed_expr(model, "q.embedding"),
        )
    };
    Ok(format!(
        "WITH q AS (
             SELECT f.id, f.hash, f.contact_id, e.embedding
             FROM face f
             JOIN face_embedding e ON e.face_id = f.id
                 AND e.model_id = {id} AND e.model_version = {version}
             WHERE NOT f.confirmed AND NOT f.pinned
               AND ($1::uuid[] IS NULL OR f.id = ANY($1))
               AND ($2::uuid IS NULL OR f.id > $2)
             ORDER BY f.id
             LIMIT $3
         )
         SELECT q.id AS face_id, q.hash, q.contact_id AS current,
                b1.contact_id AS best, b1.sim AS best_sim,
                b2.contact_id AS second, b2.sim AS second_sim
         FROM q
         LEFT JOIN LATERAL ({b1}) b1 ON true
         LEFT JOIN LATERAL ({b2}) b2 ON true
         ORDER BY q.id",
        b1 = nearest(""),
        b2 = nearest(" AND x.contact_id <> b1.contact_id"),
    ))
}

/// Decide the candidates `selection` picks, in id order.
pub async fn decisions<C: ConnectionTrait + TransactionTrait>(
    db: &C,
    model: &FaceModel,
    params: MatchParams,
    selection: Selection<'_>,
) -> anyhow::Result<Vec<Decision>> {
    #[derive(FromQueryResult)]
    struct Row {
        face_id: Uuid,
        hash: Vec<u8>,
        current: Option<Uuid>,
        best: Option<Uuid>,
        best_sim: Option<f32>,
        second: Option<Uuid>,
        second_sim: Option<f32>,
    }
    let (ids, after, limit) = match selection {
        Selection::Ids(ids) => (Some(ids.to_vec()), None, i64::MAX),
        Selection::After(after, limit) => (None, after, i64::try_from(limit).unwrap_or(i64::MAX)),
    };
    let sql = candidates_sql(model)?;
    // A savepoint when `db` is a transaction already; SET LOCAL needs one.
    let txn = db.begin().await?;
    // Strict order: the first row of each lookup must be the nearest one.
    txn.execute_unprepared("SET LOCAL hnsw.iterative_scan = strict_order")
        .await?;
    let rows = Row::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        &sql,
        [ids.into(), after.into(), limit.into()],
    ))
    .all(&txn)
    .await?;
    txn.commit().await?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let ranked: Vec<(Uuid, f32)> = [(row.best, row.best_sim), (row.second, row.second_sim)]
                .into_iter()
                .filter_map(|(c, s)| Some((c?, s?)))
                .collect();
            Decision {
                face_id: row.face_id,
                hash: row.hash,
                current: row.current,
                decided: decide(&ranked, params),
            }
        })
        .collect())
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
        crate::job::queue::enqueue_face_cluster(db, 0).await?;
        crate::job::queue::wake();
    }
    if outcome.assigned + outcome.cleared > 0 {
        tracing::info!(%outcome, "Face re-match changed suggestions");
    }
    Ok(outcome)
}
