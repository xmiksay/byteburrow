//! The partial HNSW index per embedding model identity (ADR 0020 decision
//! 3): `face_embedding` holds every model's vectors in one untyped `halfvec`
//! column, so each identity gets its own index over the typed cast,
//! restricted to its rows. Core creates it the first time it stores that
//! identity's embeddings.

use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait};
use sha2::{Digest, Sha256};

use super::{FaceModel, model_literals};

/// The index of `model`: a fixed prefix (the schema's naming rule) and a
/// hash of the identity, so no model text reaches the name.
pub fn index_name(model: &FaceModel) -> String {
    let digest = Sha256::digest(model.key().as_bytes());
    format!("idx_face_embedding_hnsw_{}", &hex::encode(digest)[..16])
}

/// The indexed expression for `model` — queries must order by exactly this
/// for the index to serve them.
pub fn indexed_expr(model: &FaceModel, column: &str) -> String {
    format!("({column}::halfvec({}))", model.dim)
}

/// Create `model`'s index unless it exists. Concurrent callers (two
/// results of a new model at once) are serialised by an advisory lock, so
/// the second finds the first's index.
pub async fn ensure(db: &DatabaseConnection, model: &FaceModel) -> anyhow::Result<()> {
    let name = index_name(model);
    if exists(db, &name).await? {
        return Ok(());
    }
    let (id, version) = model_literals(model)?;
    let txn = db.begin().await?;
    txn.execute_unprepared(
        "SELECT pg_advisory_xact_lock(hashtextextended('face_embedding_hnsw', 0))",
    )
    .await?;
    txn.execute_unprepared(&format!(
        "CREATE INDEX IF NOT EXISTS {name} ON face_embedding \
         USING hnsw ({} halfvec_cosine_ops) \
         WHERE model_id = {id} AND model_version = {version}",
        indexed_expr(model, "embedding")
    ))
    .await?;
    txn.commit().await?;
    tracing::info!(model = %model.key(), index = %name, "Created the face embedding index");
    Ok(())
}

async fn exists(db: &DatabaseConnection, name: &str) -> Result<bool, sea_orm::DbErr> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT to_regclass($1) IS NOT NULL AS v",
            [name.into()],
        ))
        .await?;
    Ok(match row {
        Some(row) => row.try_get::<bool>("", "v")?,
        None => false,
    })
}
