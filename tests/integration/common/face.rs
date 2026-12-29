//! Face fixtures (#120): `face` rows and their `face_embedding`s written
//! directly, as a stored worker result would leave them.

use byteburrow::entity::face;
use byteburrow::face::{FaceModel, vector_literal};
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, Set, Statement};
use uuid::Uuid;

/// The decision part of a face fixture.
#[derive(Debug, Clone, Copy, Default)]
pub struct State {
    pub contact_id: Option<Uuid>,
    pub confirmed: bool,
    pub pinned: bool,
    pub cluster_id: Option<Uuid>,
}

/// Insert face `index` of `hash` in `state`.
pub async fn insert(db: &DatabaseConnection, hash: &[u8], index: i16, state: State) -> face::Model {
    face::ActiveModel {
        hash: Set(hash.to_vec()),
        face_index: Set(index),
        bbox_x: Set(0.1),
        bbox_y: Set(0.1),
        bbox_w: Set(0.2),
        bbox_h: Set(0.2),
        landmarks: Set(vec![0.15; 10]),
        score: Set(0.99),
        detector_id: Set("yunet".into()),
        detector_version: Set("2023mar".into()),
        contact_id: Set(state.contact_id),
        confirmed: Set(state.confirmed),
        pinned: Set(state.pinned),
        cluster_id: Set(state.cluster_id),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert face")
}

/// Store `face_id`'s embedding of `model` (normalised here).
pub async fn embed(db: &DatabaseConnection, face_id: Uuid, model: &FaceModel, v: &[f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    let unit: Vec<f32> = v.iter().map(|x| x / norm).collect();
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO face_embedding (face_id, model_id, model_version, dim, embedding) \
         VALUES ($1, $2, $3, $4, $5::halfvec)",
        [
            face_id.into(),
            model.id.into(),
            model.version.into(),
            (unit.len() as i32).into(),
            vector_literal(&unit).into(),
        ],
    ))
    .await
    .expect("insert embedding");
}

/// A `dim`-vector pointing mostly along axis `axis`, tilted by `tilt`
/// toward axis `axis + 1`.
pub fn vector(dim: usize, axis: usize, tilt: f32) -> Vec<f32> {
    let mut v = vec![0.0; dim];
    v[axis % dim] = 1.0;
    v[(axis + 1) % dim] = tilt;
    v
}

/// A migrated scratch database (the re-match and clustering passes run over
/// every face of the model, so they must not share the suite DB).
pub async fn scratch() -> (super::scratch::ScratchDb, DatabaseConnection) {
    scratch_with(4).await
}

/// [`scratch`] with a pool of `max_connections` (1 keeps session settings).
pub async fn scratch_with(max_connections: u32) -> (super::scratch::ScratchDb, DatabaseConnection) {
    use sea_orm_migration::MigratorTrait;
    let (guard, db) =
        super::scratch::scratch_db_with(super::test_db().await, max_connections).await;
    byteburrow::migration::Migrator::up(&db, None)
        .await
        .expect("migrate scratch db");
    (guard, db)
}

/// A contact named `name`.
pub async fn contact(db: &DatabaseConnection, name: &str) -> byteburrow::entity::contact::Model {
    byteburrow::entity::contact::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert contact")
}

/// Re-read face `id`.
pub async fn reload(db: &DatabaseConnection, id: Uuid) -> face::Model {
    use sea_orm::EntityTrait;
    face::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("query face")
        .expect("face exists")
}
