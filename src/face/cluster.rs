//! Unknown-face clustering (ADR 0020 decision 6): faces that are neither
//! confirmed, pinned nor suggested are linked to their nearest unknown
//! neighbours of the active model (HNSW kNN, similarity ≥ the match
//! threshold), and the connected components (union-find over the pairs)
//! of two or more faces become clusters. A cluster's id is derived from its
//! oldest face's id ([`cluster_key`]), so a cluster keeps its id while that
//! face stays in it — without exposing that face's id (which may belong to
//! a file the caller does not see, #109).
//!
//! The kNN runs over the unknown faces in keyset pages of `batch`; only face
//! ids (never embeddings) are held in core, for the union-find. That id
//! footprint is O(unknown faces) for the whole pass — about 10 MB at 200 k
//! faces — and accepted (ADR 0020): bounding it would mean a union-find in
//! SQL for no gain at the library sizes ByteBurrow targets.

use std::collections::HashMap;

use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, FromQueryResult, Statement, TransactionTrait,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::index::indexed_expr;
use super::{FaceModel, model_literals};

/// Neighbours looked up per face.
pub const NEIGHBOURS: i64 = 10;
/// Faces whose `cluster_id` is written per statement.
const WRITE_CHUNK: usize = 1000;

/// Summary of a clustering pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ClusterOutcome {
    /// Unknown faces examined.
    pub faces: usize,
    /// Clusters (of two or more faces) written.
    pub clusters: usize,
    /// Faces in a cluster.
    pub clustered: usize,
    /// Keyset pages read.
    pub batches: usize,
}

impl std::fmt::Display for ClusterOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} unknown faces in {} batches → {} clusters of {} faces",
            self.faces, self.batches, self.clusters, self.clustered
        )
    }
}

/// Recompute every cluster of `model`'s unknown faces.
pub async fn cluster(
    db: &DatabaseConnection,
    model: &FaceModel,
    threshold: f32,
    batch: u64,
) -> anyhow::Result<ClusterOutcome> {
    let (id, version) = model_literals(model)?;
    let expr = |col: &str| indexed_expr(model, col);
    // Literal model identity so the planner can use the partial index; the
    // iterative scan keeps the HNSW search going past filtered-out rows.
    let sql = format!(
        "WITH q AS (
             SELECT f.id, e.embedding FROM face f
             JOIN face_embedding e ON e.face_id = f.id
                 AND e.model_id = {id} AND e.model_version = {version}
             WHERE NOT f.confirmed AND NOT f.pinned AND f.contact_id IS NULL
               AND ($1::uuid IS NULL OR f.id > $1)
             ORDER BY f.id LIMIT $2
         )
         SELECT q.id AS a, n.face_id AS b FROM q
         LEFT JOIN LATERAL (
             SELECT ne.face_id, {ne} <=> {qe} AS d
             FROM face_embedding ne JOIN face nf ON nf.id = ne.face_id
             WHERE ne.model_id = {id} AND ne.model_version = {version} AND ne.face_id <> q.id
               AND NOT nf.confirmed AND NOT nf.pinned AND nf.contact_id IS NULL
             ORDER BY {ne} <=> {qe}
             LIMIT {NEIGHBOURS}
         ) n ON n.d <= $3
         ORDER BY q.id",
        ne = expr("ne.embedding"),
        qe = expr("q.embedding"),
    );
    #[derive(FromQueryResult)]
    struct Pair {
        a: Uuid,
        b: Option<Uuid>,
    }
    let max_distance = f64::from(1.0 - threshold);
    // Every linked face's id lives here until the pass ends: O(unknown
    // faces) ids, while the embeddings stay in the database.
    let mut sets = UnionFind::default();
    let mut outcome = ClusterOutcome::default();
    let mut after: Option<Uuid> = None;
    loop {
        let txn = db.begin().await?;
        txn.execute_unprepared("SET LOCAL hnsw.iterative_scan = relaxed_order")
            .await?;
        let rows = Pair::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            &sql,
            [
                after.into(),
                i64::try_from(batch.max(1)).unwrap_or(i64::MAX).into(),
                max_distance.into(),
            ],
        ))
        .all(&txn)
        .await?;
        txn.commit().await?;
        let Some(last) = rows.last().map(|r| r.a) else {
            break;
        };
        outcome.batches += 1;
        for row in &rows {
            if after != Some(row.a) {
                outcome.faces += 1;
                after = Some(row.a);
            }
            if let Some(b) = row.b {
                sets.union(row.a, b);
            }
        }
        after = Some(last);
        tokio::task::yield_now().await;
    }

    let assignments = sets.components();
    outcome.clustered = assignments.len();
    outcome.clusters = {
        let mut roots: Vec<Uuid> = assignments.iter().map(|(_, c)| *c).collect();
        roots.sort();
        roots.dedup();
        roots.len()
    };
    write(db, &assignments).await?;
    Ok(outcome)
}

/// Replace every `cluster_id` by `assignments` in one transaction, so
/// readers never see the clusters half-written. A face that stopped being
/// unknown meanwhile (named, suggested, dismissed) is not put back.
async fn write(
    db: &DatabaseConnection,
    assignments: &[(Uuid, Uuid)],
) -> Result<(), sea_orm::DbErr> {
    let txn = db.begin().await?;
    txn.execute_unprepared("UPDATE face SET cluster_id = NULL WHERE cluster_id IS NOT NULL")
        .await?;
    for chunk in assignments.chunks(WRITE_CHUNK) {
        let (ids, clusters): (Vec<Uuid>, Vec<Uuid>) = chunk
            .iter()
            .map(|&(f, root)| (f, cluster_key(root)))
            .unzip();
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE face SET cluster_id = v.c FROM unnest($1::uuid[], $2::uuid[]) AS v(id, c) \
             WHERE face.id = v.id AND NOT face.confirmed AND NOT face.pinned \
               AND face.contact_id IS NULL",
            [ids.into(), clusters.into()],
        ))
        .await?;
    }
    txn.commit().await
}

/// The opaque id of the cluster rooted at face `root`: stable while that
/// face roots it, but not the face's id (nor its UUIDv7 timestamp).
pub fn cluster_key(root: Uuid) -> Uuid {
    let digest = Sha256::new()
        .chain_update(b"byteburrow face cluster\0")
        .chain_update(root.as_bytes())
        .finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

/// Union-find over face ids; a component is named by its smallest id (the
/// oldest face: ids are UUIDv7).
#[derive(Default)]
pub(crate) struct UnionFind {
    parent: HashMap<Uuid, Uuid>,
}

impl UnionFind {
    fn find(&mut self, x: Uuid) -> Uuid {
        let mut root = x;
        while let Some(&p) = self.parent.get(&root) {
            if p == root {
                break;
            }
            root = p;
        }
        // Path compression.
        let mut cur = x;
        while cur != root {
            let next = self.parent.get(&cur).copied().unwrap_or(root);
            self.parent.insert(cur, root);
            cur = next;
        }
        root
    }

    pub(crate) fn union(&mut self, a: Uuid, b: Uuid) {
        self.parent.entry(a).or_insert(a);
        self.parent.entry(b).or_insert(b);
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            // The smaller id roots the merged set.
            let (root, child) = if ra < rb { (ra, rb) } else { (rb, ra) };
            self.parent.insert(child, root);
        }
    }

    /// `(face, cluster)` for every face linked to at least one other,
    /// sorted by face.
    pub(crate) fn components(&mut self) -> Vec<(Uuid, Uuid)> {
        let mut keys: Vec<Uuid> = self.parent.keys().copied().collect();
        keys.sort();
        keys.into_iter().map(|k| (k, self.find(k))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_are_named_by_their_smallest_id() {
        let id = Uuid::from_u128;
        let mut uf = UnionFind::default();
        uf.union(id(5), id(3));
        uf.union(id(3), id(9));
        uf.union(id(7), id(8));
        uf.union(id(9), id(5));
        assert_eq!(
            uf.components(),
            vec![
                (id(3), id(3)),
                (id(5), id(3)),
                (id(7), id(7)),
                (id(8), id(7)),
                (id(9), id(3)),
            ]
        );
    }

    #[test]
    fn a_cluster_key_is_stable_and_hides_its_root() {
        let root = Uuid::now_v7();
        assert_eq!(cluster_key(root), cluster_key(root));
        assert_ne!(cluster_key(root), root);
        assert_ne!(cluster_key(root), cluster_key(Uuid::now_v7()));
        assert_eq!(cluster_key(root).get_version_num(), 8);
    }
}
