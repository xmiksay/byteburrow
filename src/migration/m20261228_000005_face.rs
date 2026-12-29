//! Faces on pgvector (#120, ADR 0020): `face_reference` (one row per face
//! *and* model, a `bytea` embedding) is replaced by `face` — the detected
//! face and the user's decision about it, model-independent — and
//! `face_embedding`, one `halfvec` per face and embedding model. Databases
//! are recreated (#93), so nothing is carried over.
//!
//! The per-model HNSW indexes are not created here: core creates one when
//! it first stores a model identity (`face::index`).

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: &str = r#"
DROP TABLE IF EXISTS face_reference;

CREATE TABLE face (
    id uuid NOT NULL,
    hash bytea NOT NULL,
    face_index smallint NOT NULL,
    bbox_x real NOT NULL,
    bbox_y real NOT NULL,
    bbox_w real NOT NULL,
    bbox_h real NOT NULL,
    landmarks real[] NOT NULL,
    score real NOT NULL,
    detector_id text NOT NULL,
    detector_version text NOT NULL,
    contact_id uuid,
    confirmed boolean NOT NULL DEFAULT false,
    pinned boolean NOT NULL DEFAULT false,
    cluster_id uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT pk_face PRIMARY KEY (id),
    CONSTRAINT fk_face_contact_id FOREIGN KEY (contact_id)
        REFERENCES contact (id) ON DELETE SET NULL,
    CONSTRAINT ck_face_landmarks CHECK (cardinality(landmarks) = 10)
);
CREATE UNIQUE INDEX uq_face_hash_face_index ON face (hash, face_index);
CREATE INDEX idx_face_contact_id ON face (contact_id);
CREATE INDEX idx_face_cluster_id ON face (cluster_id) WHERE cluster_id IS NOT NULL;

CREATE TABLE face_embedding (
    face_id uuid NOT NULL,
    model_id text NOT NULL,
    model_version text NOT NULL,
    dim integer NOT NULL,
    embedding halfvec NOT NULL,
    CONSTRAINT pk_face_embedding PRIMARY KEY (face_id, model_id, model_version),
    CONSTRAINT fk_face_embedding_face_id FOREIGN KEY (face_id)
        REFERENCES face (id) ON DELETE CASCADE,
    CONSTRAINT ck_face_embedding_dim CHECK (vector_dims(embedding) = dim)
);
"#;

const DOWN: &str = r#"
DROP TABLE IF EXISTS face_embedding;
DROP TABLE IF EXISTS face;

CREATE TABLE face_reference (
    id uuid NOT NULL,
    contact_id uuid,
    hash bytea NOT NULL,
    face_index smallint NOT NULL,
    bbox_x integer NOT NULL,
    bbox_y integer NOT NULL,
    bbox_w integer NOT NULL,
    bbox_h integer NOT NULL,
    embedding bytea NOT NULL,
    model_id text NOT NULL,
    model_version text NOT NULL,
    dim integer NOT NULL,
    confirmed boolean NOT NULL DEFAULT false,
    pinned boolean NOT NULL DEFAULT false,
    CONSTRAINT pk_face_reference PRIMARY KEY (id),
    CONSTRAINT fk_face_reference_contact_id FOREIGN KEY (contact_id)
        REFERENCES contact (id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX uq_face_reference_hash_face_index ON face_reference (hash, face_index);
CREATE INDEX idx_face_reference_contact_id ON face_reference (contact_id);
"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(drop)
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(DOWN).await.map(drop)
    }
}
